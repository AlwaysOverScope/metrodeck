//! Behaviour against a fake CloudKit Web Services server. Each test pins one rule the real
//! service imposes (single-use rotating tokens, 421 sign-in, throttling, per-record errors).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use axum::{Json, Router};
use metrodeck_cloudkit::client::ROTATED_TOKEN_HEADER;
use metrodeck_cloudkit::{
    CloudKitClient, CloudKitConfig, CloudKitError, Database, Environment, FileTokenStore, MemoryTokenStore,
    OperationType, Record, RecordOperation, RecordResult, TokenStore,
};
use reqwest::Method;
use serde_json::{json, Value};

const ROTATE_HEADER: &str = ROTATED_TOKEN_HEADER;

/// One raw request, without the typed operations' retries.
async fn raw(ck: &CloudKitClient) -> Result<Value, CloudKitError> {
    ck.request(Method::GET, Database::Public, "users/current", None).await
}

/// Fake server state: the single currently valid web auth token, a scripted response for the
/// next call (if any), and concurrency tracking.
#[derive(Default)]
struct Fake {
    valid_token: Mutex<Option<String>>,
    generation: AtomicUsize,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    script: Mutex<Vec<(u16, Value, Vec<(&'static str, String)>)>>,
    seen_tokens: Mutex<Vec<Option<String>>>,
    uploads: Mutex<Vec<Vec<u8>>>,
}

type Shared = Arc<Fake>;

async fn api(State(fake): State<Shared>, Query(q): Query<HashMap<String, String>>, body: Option<Json<Value>>) -> Response {
    let now = fake.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    fake.max_in_flight.fetch_max(now, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await; // widen any race window
    let resp = handle(&fake, &q, body.map(|b| b.0));
    fake.in_flight.fetch_sub(1, Ordering::SeqCst);
    resp
}

fn handle(fake: &Fake, q: &HashMap<String, String>, body: Option<Value>) -> Response {
    assert_eq!(q.get("ckAPIToken").map(String::as_str), Some("api-123"), "API token on every call");
    let sent = q.get("ckWebAuthToken").cloned();
    fake.seen_tokens.lock().unwrap().push(sent.clone());

    if let Some((status, body, headers)) = fake.script.lock().unwrap().pop() {
        let mut r = (StatusCode::from_u16(status).unwrap(), Json(body)).into_response();
        for (k, v) in headers {
            r.headers_mut().insert(k, v.parse().unwrap());
        }
        return r;
    }

    // Single-use token semantics: the sent token must be the current one; answer with a new one.
    let mut valid = fake.valid_token.lock().unwrap();
    if sent.is_none() || sent != *valid {
        return (
            StatusCode::from_u16(421).unwrap(),
            Json(json!({ "serverErrorCode": "AUTHENTICATION_REQUIRED", "redirectURL": "https://idmsa.apple.com/IDMSWebAuth/auth?x=1" })),
        )
            .into_response();
    }
    let next = format!("tok-{}", fake.generation.fetch_add(1, Ordering::SeqCst) + 1);
    *valid = Some(next.clone());
    let mut payload = json!({ "userRecordName": "_abc123" });
    if let Some(b) = body {
        if let Some(ops) = b.get("operations").and_then(Value::as_array) {
            let records: Vec<Value> = ops
                .iter()
                .map(|op| {
                    let mut r = op["record"].clone();
                    if r["recordName"] == "conflicting" {
                        json!({ "recordName": "conflicting", "serverErrorCode": "CONFLICT", "reason": "changed" })
                    } else {
                        r["recordChangeTag"] = json!("tag-1");
                        r
                    }
                })
                .collect();
            payload = json!({ "records": records });
        }
        if b.get("tokens").is_some() {
            payload = json!({ "tokens": [{ "url": format!("{}/upload", q.get("base").cloned().unwrap_or_default()) }] });
        }
    }
    let mut r = Json(payload).into_response();
    r.headers_mut().insert(ROTATE_HEADER, next.parse().unwrap());
    r
}

async fn upload(State(fake): State<Shared>, body: axum::body::Bytes) -> Json<Value> {
    fake.uploads.lock().unwrap().push(body.to_vec());
    Json(json!({ "singleFile": { "receipt": "rcpt-1", "size": body.len(), "fileChecksum": "abc" } }))
}

async fn start(fake: Shared) -> String {
    let app = Router::new()
        .route("/upload", post(upload))
        .route("/database/1/{*rest}", any(api))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn client(base: &str, store: Arc<dyn TokenStore>) -> CloudKitClient {
    let mut cfg = CloudKitConfig::new("iCloud.dev.metrodeck.app", Environment::Development, "api-123");
    cfg.base_url = base.to_string();
    CloudKitClient::new(cfg, store)
}

#[tokio::test]
async fn unauthenticated_call_asks_for_sign_in_with_apples_url() {
    let fake = Shared::default();
    let base = start(fake.clone()).await;
    let store = Arc::new(MemoryTokenStore::default());
    let err = client(&base, store.clone()).current_user().await.unwrap_err();
    match err {
        CloudKitError::AuthRequired { redirect_url } => {
            assert_eq!(redirect_url.as_deref(), Some("https://idmsa.apple.com/IDMSWebAuth/auth?x=1"))
        }
        other => panic!("expected AuthRequired, got {other:?}"),
    }
    assert_eq!(fake.seen_tokens.lock().unwrap()[0], None, "no web auth token sent when signed out");
}

#[tokio::test]
async fn every_response_rotates_the_token_and_the_new_one_is_persisted() {
    let fake = Shared::default();
    *fake.valid_token.lock().unwrap() = Some("signin-token".into());
    let base = start(fake.clone()).await;
    let store = Arc::new(MemoryTokenStore::with_token("signin-token"));
    let ck = client(&base, store.clone());

    for _ in 0..3 {
        ck.current_user().await.expect("session stays valid across rotations");
    }
    assert_eq!(
        *fake.seen_tokens.lock().unwrap(),
        vec![Some("signin-token".into()), Some("tok-1".into()), Some("tok-2".into())],
        "each request must use the token returned by the previous one"
    );
    assert_eq!(store.load().unwrap().as_deref(), Some("tok-3"));
    assert_eq!(ck.rotations_seen(), 3);
}

#[tokio::test]
async fn concurrent_callers_never_reuse_a_token() {
    let fake = Shared::default();
    *fake.valid_token.lock().unwrap() = Some("signin-token".into());
    let base = start(fake.clone()).await;
    let ck = Arc::new(client(&base, Arc::new(MemoryTokenStore::with_token("signin-token"))));

    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let ck = ck.clone();
            tokio::spawn(async move { ck.current_user().await })
        })
        .collect();
    for t in tasks {
        t.await.unwrap().expect("no request may fail from a reused single-use token");
    }
    assert_eq!(fake.max_in_flight.load(Ordering::SeqCst), 1, "requests must be serialized");
}

#[tokio::test]
async fn expired_session_is_cleared_and_never_resent() {
    let fake = Shared::default();
    *fake.valid_token.lock().unwrap() = Some("current".into());
    let base = start(fake.clone()).await;
    let store = Arc::new(MemoryTokenStore::with_token("stale"));
    let ck = client(&base, store.clone());

    assert!(matches!(ck.current_user().await, Err(CloudKitError::AuthRequired { .. })));
    assert_eq!(store.load().unwrap(), None, "a rejected token is dropped");
    let _ = ck.current_user().await;
    assert_eq!(fake.seen_tokens.lock().unwrap()[1], None, "and not sent again");
}

#[tokio::test]
async fn throttling_and_quota_map_to_typed_errors() {
    let fake = Shared::default();
    let base = start(fake.clone()).await;
    let ck = client(&base, Arc::new(MemoryTokenStore::with_token("t")));

    fake.script.lock().unwrap().push((429, json!({ "serverErrorCode": "THROTTLED" }), vec![("retry-after", "7".into())]));
    match raw(&ck).await {
        Err(e @ CloudKitError::Throttled { retry_after }) => {
            assert_eq!(retry_after, Some(Duration::from_secs(7)));
            assert!(e.is_transient());
        }
        other => panic!("expected Throttled, got {other:?}"),
    }

    fake.script.lock().unwrap().push((413, json!({ "serverErrorCode": "QUOTA_EXCEEDED" }), vec![]));
    assert!(matches!(ck.current_user().await, Err(CloudKitError::QuotaExceeded)));
}

#[tokio::test]
async fn rotation_is_saved_even_when_the_call_fails() {
    // The token we sent is dead whatever the status; losing the replacement logs the user out.
    let fake = Shared::default();
    let base = start(fake.clone()).await;
    let store = Arc::new(MemoryTokenStore::with_token("t0"));
    let ck = client(&base, store.clone());
    fake.script
        .lock()
        .unwrap()
        .push((500, json!({ "serverErrorCode": "INTERNAL_ERROR" }), vec![(ROTATE_HEADER, "t1".into())]));
    assert!(raw(&ck).await.is_err());
    assert_eq!(store.load().unwrap().as_deref(), Some("t1"));
}

#[tokio::test]
async fn record_errors_inside_a_200_are_reported_per_record() {
    let fake = Shared::default();
    *fake.valid_token.lock().unwrap() = Some("t".into());
    let base = start(fake.clone()).await;
    let ck = client(&base, Arc::new(MemoryTokenStore::with_token("t")));
    let ops = vec![
        RecordOperation {
            operation_type: OperationType::ForceUpdate,
            record: Record::new("SyncBundle", "ok").with_field("version", json!(3)),
        },
        RecordOperation { operation_type: OperationType::Update, record: Record::new("SyncBundle", "conflicting") },
    ];
    let results = ck.modify_records("MetroDeck", &ops).await.unwrap();
    match &results[0] {
        RecordResult::Ok(r) => {
            assert_eq!(r.field("version"), Some(&json!(3)));
            assert_eq!(r.record_change_tag.as_deref(), Some("tag-1"));
        }
        other => panic!("expected Ok, got {other:?}"),
    }
    assert!(matches!(&results[1], RecordResult::Err { server_error_code, .. } if server_error_code == "CONFLICT"));
}

#[tokio::test]
async fn asset_upload_is_two_steps_and_returns_the_field_value() {
    let fake = Shared::default();
    *fake.valid_token.lock().unwrap() = Some("t".into());
    let base = start(fake.clone()).await;
    let mut cfg = CloudKitConfig::new("iCloud.dev.metrodeck.app", Environment::Development, "api-123");
    cfg.base_url = base.clone();
    let ck = CloudKitClient::new(cfg, Arc::new(MemoryTokenStore::with_token("t")));
    // The fake builds the upload URL from a `base` query param; route it via a scripted reply.
    fake.script.lock().unwrap().push((200, json!({ "tokens": [{ "url": format!("{base}/upload") }] }), vec![]));
    let value = ck
        .upload_asset("MetroDeck", "SyncBundle", "bundle", "data", b"encrypted bundle".to_vec())
        .await
        .unwrap();
    assert_eq!(value["receipt"], "rcpt-1");
    assert_eq!(fake.uploads.lock().unwrap()[0], b"encrypted bundle");
}

#[test]
fn file_token_store_round_trips_privately() {
    let dir = std::env::temp_dir().join(format!("md-ck-token-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = FileTokenStore::new(dir.join("icloud/web-auth-token"));
    assert_eq!(store.load().unwrap(), None);
    store.save("abc+/=").unwrap();
    assert_eq!(store.load().unwrap().as_deref(), Some("abc+/="));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "token file must be owner-only");
    }
    store.clear().unwrap();
    assert_eq!(store.load().unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn typed_operations_retry_transient_errors_with_the_rotated_token() {
    let fake = Shared::default();
    *fake.valid_token.lock().unwrap() = Some("t1".into());
    let base = start(fake.clone()).await;
    let store = Arc::new(MemoryTokenStore::with_token("t0"));
    let ck = client(&base, store.clone());
    // Apple rejects the first try (503, retry after 1s) but still rotates t0 -> t1.
    fake.script.lock().unwrap().push((
        503,
        json!({ "serverErrorCode": "TRY_AGAIN_LATER" }),
        vec![("retry-after", "1".into()), (ROTATE_HEADER, "t1".into())],
    ));
    ck.current_user().await.expect("retried after the transient error");
    let seen = fake.seen_tokens.lock().unwrap().clone();
    assert_eq!(seen, vec![Some("t0".into()), Some("t1".into())], "the retry must use the rotated token");
}

#[tokio::test]
async fn sign_in_conflict_and_quota_errors_are_never_retried() {
    let fake = Shared::default();
    let base = start(fake.clone()).await;
    let ck = client(&base, Arc::new(MemoryTokenStore::with_token("t")));
    for (status, code) in [(421, "AUTHENTICATION_REQUIRED"), (409, "CONFLICT"), (413, "QUOTA_EXCEEDED")] {
        let before = fake.seen_tokens.lock().unwrap().len();
        fake.script.lock().unwrap().push((status, json!({ "serverErrorCode": code }), vec![]));
        assert!(ck.current_user().await.is_err());
        assert_eq!(fake.seen_tokens.lock().unwrap().len() - before, 1, "{code} must not be retried");
    }
}

#[tokio::test]
async fn errors_and_debug_output_never_contain_tokens() {
    // Nothing listens on this port: reqwest's error would normally include the full URL.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut cfg = CloudKitConfig::new("iCloud.dev.metrodeck.app", Environment::Development, "api-SECRET-123");
    cfg.base_url = dead;
    assert!(!format!("{cfg:?}").contains("api-SECRET-123"), "config Debug must redact the API token");
    let ck = CloudKitClient::new(cfg, Arc::new(MemoryTokenStore::with_token("web-SECRET-456")));
    let err = raw(&ck).await.unwrap_err();
    let text = format!("{err} {err:?}");
    assert!(matches!(err, CloudKitError::Network(_)));
    for secret in ["api-SECRET-123", "web-SECRET-456", "ckAPIToken", "ckWebAuthToken"] {
        assert!(!text.contains(secret), "error leaks {secret}: {text}");
    }
}
