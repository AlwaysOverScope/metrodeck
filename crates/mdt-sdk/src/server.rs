use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Standard `/health` payload returned by `auto-entity-tools` HTTP services.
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

/// Verify an optional `Authorization: Bearer <token>` header against a configured service token.
///
/// If `expected_token` is `None` or empty, requests are allowed (for localhost-bound dev services).
pub fn verify_bearer_token(
    headers: &HeaderMap,
    expected_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let Some(expected) = expected_token.filter(|t| !t.is_empty()) else {
        return Ok(());
    };

    let provided = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "))
        .map(str::trim);

    if provided == Some(expected) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "missing or invalid bearer token"
            })),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_router_returns_expected_json() {
        let app = health_router("aet-test", "0.1.0");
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
        assert_eq!(payload.service, "aet-test");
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
    }
}
