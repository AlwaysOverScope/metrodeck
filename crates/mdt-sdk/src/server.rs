use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Standard `/health` payload returned by `metrodeck-tools` HTTP services.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthPayload {
    pub ok: bool,
    pub service: String,
    pub version: String,
    pub timestamp: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
}

/// Static metadata passed into the shared Axum `/health` handler.
#[derive(Debug, Clone)]
pub struct HealthMeta {
    pub service: String,
    pub version: String,
    pub extra: Option<Value>,
}

impl HealthMeta {
    pub fn new(service: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            version: version.into(),
            extra: None,
        }
    }

    pub fn with_extra(mut self, extra: Value) -> Self {
        self.extra = Some(extra);
        self
    }
}

/// Shared Axum handler for `GET /health`.
pub async fn health_handler(State(meta): State<HealthMeta>) -> Json<HealthPayload> {
    Json(HealthPayload {
        ok: true,
        service: meta.service,
        version: meta.version,
        timestamp: Utc::now(),
        extra: meta.extra,
    })
}

/// Build a mountable Axum router providing `GET /health`.
pub fn health_router(service: impl Into<String>, version: impl Into<String>) -> Router {
    let meta = HealthMeta::new(service, version);
    Router::new()
        .route("/health", get(health_handler))
        .with_state(meta)
}

/// Build a mountable Axum router providing `GET /health` with extra structured fields.
pub fn health_router_with_extra(
    service: impl Into<String>,
    version: impl Into<String>,
    extra: Value,
) -> Router {
    let meta = HealthMeta::new(service, version).with_extra(extra);
    Router::new()
        .route("/health", get(health_handler))
        .with_state(meta)
}

/// Constant-time byte slice equality comparison to prevent timing side-channels
/// when comparing authentication tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff: u8 = if a.len() == b.len() { 0 } else { 1 };
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn is_loopback_host_header(host: &str) -> bool {
    let trimmed = host.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    if host_only == "localhost" {
        return true;
    }
    host_only
        .parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Verify that a non-loopback bind address has a non-empty bearer auth token configured.
pub fn require_auth_for_bind(bind_addr: &str, auth_token: Option<&str>) -> Result<(), String> {
    if auth_token.map(str::trim).is_some_and(|t| !t.is_empty()) {
        return Ok(());
    }
    if is_loopback_host_header(bind_addr) {
        return Ok(());
    }
    Err(format!(
        "refusing to bind '{bind_addr}' on a non-loopback interface without an auth token"
    ))
}

fn unauthorized() -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "ok": false,
            "error": "missing or invalid bearer token"
        })),
    )
}

/// Verify an `Authorization: Bearer <token>` header using constant-time byte comparison.
///
/// - When `expected_token` is `Some(tok)`:
///   - A blank/empty token fails closed (`401 Unauthorized`).
///   - Otherwise requires exact constant-time match against `Bearer <tok>`.
/// - When `expected_token` is `None`:
///   - Allows localhost-only / headerless in-process dev/test requests,
///   - Fails closed (`401 Unauthorized`) if a non-loopback `Host` header is present.
pub fn verify_bearer_token(
    headers: &HeaderMap,
    expected_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let expected = match expected_token {
        None => {
            if let Some(host) = headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok())
            {
                if !is_loopback_host_header(host) {
                    return Err(unauthorized());
                }
            }
            return Ok(());
        }
        Some(raw) => {
            let t = raw.trim();
            if t.is_empty() {
                return Err(unauthorized());
            }
            t
        }
    };

    let provided = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "))
        .map(str::trim);

    match provided {
        Some(tok) if constant_time_eq(tok.as_bytes(), expected.as_bytes()) => Ok(()),
        _ => Err(unauthorized()),
    }
}

/// Strict bearer-token verification that ALWAYS fails closed when `expected_token` is `None` or blank.
pub fn verify_bearer_token_strict(
    headers: &HeaderMap,
    expected_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let Some(expected) = expected_token.map(str::trim).filter(|t| !t.is_empty()) else {
        return Err(unauthorized());
    };
    verify_bearer_token(headers, Some(expected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_router_returns_expected_json() {
        let app = health_router("mdt-test", "0.1.0");
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 16)
            .await
            .unwrap();
        let payload: HealthPayload = serde_json::from_slice(&bytes).unwrap();
        assert!(payload.ok);
        assert_eq!(payload.service, "mdt-test");
        assert_eq!(payload.version, "0.1.0");
    }

    #[test]
    fn bearer_token_verification_enforces_token_when_set() {
        let mut headers = HeaderMap::new();
        assert!(verify_bearer_token(&headers, None).is_ok());
        assert!(verify_bearer_token(&headers, Some("secret-123")).is_err());

        headers.insert(AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert!(verify_bearer_token(&headers, Some("secret-123")).is_err());

        headers.insert(AUTHORIZATION, "Bearer secret-123".parse().unwrap());
        assert!(verify_bearer_token(&headers, Some("secret-123")).is_ok());

        // Blank configured token fails closed
        assert!(verify_bearer_token(&headers, Some("")).is_err());
        assert!(verify_bearer_token(&headers, Some("   ")).is_err());

        // Strict verification always fails closed on None
        assert!(verify_bearer_token_strict(&headers, None).is_err());
        assert!(verify_bearer_token_strict(&headers, Some("secret-123")).is_ok());
    }

    #[test]
    fn none_token_fails_closed_on_non_loopback_host_and_constant_time_eq_works() {
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"short", b"longer-token"));

        let mut remote_headers = HeaderMap::new();
        remote_headers.insert(
            axum::http::header::HOST,
            "192.168.1.50:7830".parse().unwrap(),
        );
        assert!(verify_bearer_token(&remote_headers, None).is_err());

        let mut local_headers = HeaderMap::new();
        local_headers.insert(axum::http::header::HOST, "127.0.0.1:7830".parse().unwrap());
        assert!(verify_bearer_token(&local_headers, None).is_ok());

        assert!(require_auth_for_bind("127.0.0.1:7830", None).is_ok());
        assert!(require_auth_for_bind("0.0.0.0:7830", None).is_err());
        assert!(require_auth_for_bind("0.0.0.0:7830", Some("tok")).is_ok());
    }
}
