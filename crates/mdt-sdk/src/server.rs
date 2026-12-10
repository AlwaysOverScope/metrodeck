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
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if trimmed == "localhost" {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((inside, suffix)) = rest.split_once(']') else {
            return false;
        };
        let valid_suffix = suffix.is_empty()
            || suffix
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .is_some();
        if !valid_suffix {
            return false;
        }
        return inside
            .parse::<std::net::Ipv6Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    }
    if trimmed.contains('[') || trimmed.contains(']') {
        return false;
    }
    if let Some((host_only, port_str)) = trimmed.split_once(':') {
        if port_str.parse::<u16>().is_err() {
            return false;
        }
        if host_only == "localhost" {
            return true;
        }
        return host_only
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    }
    false
}

/// Returns `true` if `bind_addr` refers strictly to a loopback host/IP (`127.0.0.0/8`, `[::1]`, `localhost`).
pub fn is_loopback_bind_addr(bind_addr: &str) -> bool {
    is_loopback_host_header(bind_addr)
}

/// Generate a cryptographically random 256-bit bearer token using OS entropy.
pub fn generate_random_bearer_token() -> String {
    format!(
        "mdt_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Read a bearer auth token from a regular (non-symlink) file on disk, trimming trailing newlines.
pub fn read_auth_token_file(path: &std::path::Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to inspect auth token file '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "refusing symlink or non-regular auth token file '{}'",
            path.display()
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read auth token file '{}': {e}", path.display()))?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err(format!("auth token file '{}' is empty", path.display()));
    }
    Ok(trimmed)
}

/// Resolve a service bearer auth token from `--auth-token-file`, `--auth-token`, or a fallback
/// environment variable (e.g. `MDT_AUTH_TOKEN`).
///
/// Auto-generates a fresh random bearer token (returning `generated = true`) whenever:
/// - `bind_addr` is non-loopback (always requires bearer authentication), OR
/// - `strict_auth` is enabled and `insecure_no_auth` is `false`.
pub fn resolve_service_auth_token(
    cli_token: Option<String>,
    token_file: Option<&std::path::Path>,
    fallback_env_var: &str,
    bind_addr: &str,
    strict_auth: bool,
    insecure_no_auth: bool,
) -> Result<(Option<String>, bool), String> {
    if let Some(path) = token_file {
        return Ok((Some(read_auth_token_file(path)?), false));
    }
    if let Some(tok) = cli_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok((Some(tok), false));
    }
    if let Ok(env_tok) = std::env::var(fallback_env_var) {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Ok((Some(trimmed.to_string()), false));
        }
    }
    if !is_loopback_bind_addr(bind_addr) || (strict_auth && !insecure_no_auth) {
        return Ok((Some(generate_random_bearer_token()), true));
    }
    Ok((None, false))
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
/// Strongly prefer configuring an explicit `expected_token` (or calling
/// [`verify_bearer_token_strict`]) for all production deployments.
///
/// - When `expected_token` is `Some(tok)`:
///   - A blank/empty token fails closed (`401 Unauthorized`).
///   - Otherwise requires exact constant-time match against `Bearer <tok>`.
/// - When `expected_token` is `None` (local loopback-only fallback):
///   - Fails closed (`401 Unauthorized`) unless a valid UTF-8 loopback `Host` header
///     (`localhost`, `127.0.0.0/8`, `[::1]`, with optional `:port`) is present.
///   - Rejects browser cross-site / CORS requests carrying an `Origin` header or a
///     `Sec-Fetch-Site` header other than `"none"` (defense-in-depth against browser
///     CSRF and DNS-rebinding attacks against unauthenticated loopback daemons).
pub fn verify_bearer_token(
    headers: &HeaderMap,
    expected_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let expected = match expected_token {
        None => {
            if headers.contains_key(axum::http::header::ORIGIN) {
                return Err(unauthorized());
            }
            if let Some(sfs) = headers.get("sec-fetch-site") {
                let Ok(val) = sfs.to_str() else {
                    return Err(unauthorized());
                };
                if !val.trim().eq_ignore_ascii_case("none") {
                    return Err(unauthorized());
                }
            }
            let Some(raw_host) = headers.get(axum::http::header::HOST) else {
                return Err(unauthorized());
            };
            let Ok(host) = raw_host.to_str() else {
                return Err(unauthorized());
            };
            if !is_loopback_host_header(host) {
                return Err(unauthorized());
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
        // Missing Host header fails closed when expected_token is None
        assert!(verify_bearer_token(&headers, None).is_err());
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
    fn none_token_fails_closed_on_missing_malformed_or_non_loopback_host() {
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"short", b"longer-token"));

        // Missing Host fails closed
        assert!(verify_bearer_token(&HeaderMap::new(), None).is_err());

        // Non-UTF-8 Host fails closed
        let mut bad_utf8 = HeaderMap::new();
        bad_utf8.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_bytes(b"127.0.0.1\xff").unwrap(),
        );
        assert!(verify_bearer_token(&bad_utf8, None).is_err());

        // Spoofed IPv6 bracket suffix `[::1]evil.com` fails closed
        let mut spoofed = HeaderMap::new();
        spoofed.insert(axum::http::header::HOST, "[::1]evil.com".parse().unwrap());
        assert!(verify_bearer_token(&spoofed, None).is_err());

        let mut bad_port = HeaderMap::new();
        bad_port.insert(axum::http::header::HOST, "[::1]:notaport".parse().unwrap());
        assert!(verify_bearer_token(&bad_port, None).is_err());

        let mut remote_headers = HeaderMap::new();
        remote_headers.insert(
            axum::http::header::HOST,
            "192.168.1.50:7830".parse().unwrap(),
        );
        assert!(verify_bearer_token(&remote_headers, None).is_err());

        // Valid loopback hosts succeed
        for valid in ["127.0.0.1:7830", "127.0.0.1", "localhost", "localhost:7830", "[::1]", "[::1]:7830"] {
            let mut local_headers = HeaderMap::new();
            local_headers.insert(axum::http::header::HOST, valid.parse().unwrap());
            assert!(verify_bearer_token(&local_headers, None).is_ok(), "expected '{valid}' to be allowed");
        }

        // Cross-site browser requests (Origin / Sec-Fetch-Site) are rejected when auth_token is None
        let mut with_origin = HeaderMap::new();
        with_origin.insert(axum::http::header::HOST, "127.0.0.1:7830".parse().unwrap());
        with_origin.insert(axum::http::header::ORIGIN, "https://evil.example".parse().unwrap());
        assert!(verify_bearer_token(&with_origin, None).is_err());

        let mut with_sfs = HeaderMap::new();
        with_sfs.insert(axum::http::header::HOST, "127.0.0.1:7830".parse().unwrap());
        with_sfs.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(verify_bearer_token(&with_sfs, None).is_err());

        assert!(require_auth_for_bind("127.0.0.1:7830", None).is_ok());
        assert!(require_auth_for_bind("[::1]:7830", None).is_ok());
        assert!(require_auth_for_bind("0.0.0.0:7830", None).is_err());
        assert!(require_auth_for_bind("[::1]evil.com", None).is_err());
        assert!(require_auth_for_bind("0.0.0.0:7830", Some("tok")).is_ok());
    }

    #[test]
    fn resolve_service_auth_token_autogenerates_for_non_loopback_or_strict_and_reads_file() {
        let (tok_non_loopback, gen1) = resolve_service_auth_token(
            None,
            None,
            "MDT_TEST_NONEXISTENT_AUTH_ENV_1",
            "0.0.0.0:7830",
            false,
            false,
        )
        .unwrap();
        assert!(gen1);
        assert!(tok_non_loopback.as_deref().unwrap().starts_with("mdt_"));

        let (tok_strict, gen2) = resolve_service_auth_token(
            None,
            None,
            "MDT_TEST_NONEXISTENT_AUTH_ENV_1",
            "127.0.0.1:7830",
            true,
            false,
        )
        .unwrap();
        assert!(gen2);
        assert!(tok_strict.as_deref().unwrap().len() >= 60);

        let (tok_loopback, gen3) = resolve_service_auth_token(
            None,
            None,
            "MDT_TEST_NONEXISTENT_AUTH_ENV_1",
            "127.0.0.1:7830",
            false,
            false,
        )
        .unwrap();
        assert!(!gen3);
        assert!(tok_loopback.is_none());

        let tmp = std::env::temp_dir().join(format!(
            "mdt-sdk-tok-test-{}.txt",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&tmp, "file-secret-token\n").unwrap();
        let (tok_file, gen4) = resolve_service_auth_token(
            None,
            Some(&tmp),
            "MDT_TEST_NONEXISTENT_AUTH_ENV_1",
            "127.0.0.1:7830",
            true,
            false,
        )
        .unwrap();
        assert!(!gen4);
        assert_eq!(tok_file.as_deref(), Some("file-secret-token"));
        let _ = std::fs::remove_file(&tmp);
    }
}
