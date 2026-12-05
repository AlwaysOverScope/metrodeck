//! Global OIDC (RS256 JWKS) & Pairing-Token Auth Middleware for `ae-daemon`.
//!
//! Security model:
//! - When `auth_mode == Disabled` (default for local `127.0.0.1` dev), all requests pass.
//! - When `auth_mode == Oidc` or `PairingToken`:
//!   - `OPTIONS`, `GET /health`, and `GET /api/v1/account/oauth/callback` stay reachable.
//!   - Direct loopback (`127.0.0.1` / `::1`) requests without `X-Forwarded-For` are allowed so
//!     local MCP/CLI/git-credential-helper calls on the host work seamlessly.
//!   - Every non-loopback request (LAN, Tailscale, Public) MUST present a valid credential via
//!     `Authorization: Bearer <token>` or `?token=<token>` (for WebSocket / EventSource clients).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use metrodeck_protocol::InfraAuthMode;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::signature::{
    RsaPublicKeyComponents, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED,
    ED25519, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA512,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::RwLock;

use crate::state::AppState;

/// Crypto-agile JWT signature algorithms supported by MetroDeck's OIDC verifier,
/// spanning classical RSA/ECDSA/EdDSA and NIST FIPS 204 post-quantum ML-DSA.
pub const SUPPORTED_OIDC_ALGS: &[&str] = &[
    "RS256",
    "RS384",
    "RS512",
    "ES256",
    "ES384",
    "EdDSA",
    "ML-DSA-65",
    "ML-DSA-87",
];

const CLOCK_SKEW_SECS: i64 = 30;
const JWKS_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JwtClaims {
    sub: String,
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OidcDiscoveryDoc {
    jwks_uri: String,
}

#[derive(Debug, Deserialize)]
struct JwksDocument {
    keys: Vec<JwkKey>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwkKey {
    #[serde(default)]
    kid: Option<String>,
    kty: String,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
    /// Public key field for IETF `AKP` (Algorithm Key Pair) post-quantum JWKs (`ML-DSA-65` / `ML-DSA-87`).
    #[serde(default, rename = "pub")]
    pub_key: Option<String>,
}

/// Verify a JWT signature against a single JWK with strict key-type & algorithm binding
/// (prevents `alg=none` and cross-algorithm key-confusion attacks).
fn verify_jwk_signature(
    alg: &str,
    jwk: &JwkKey,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> bool {
    if let Some(ref key_alg) = jwk.alg {
        if key_alg != alg {
            return false;
        }
    }
    match alg {
        "RS256" | "RS384" | "RS512" => {
            if jwk.kty != "RSA" {
                return false;
            }
            let (Some(n_b64), Some(e_b64)) = (&jwk.n, &jwk.e) else {
                return false;
            };
            let (Ok(n), Ok(e)) = (URL_SAFE_NO_PAD.decode(n_b64), URL_SAFE_NO_PAD.decode(e_b64))
            else {
                return false;
            };
            let params = match alg {
                "RS256" => &RSA_PKCS1_2048_8192_SHA256,
                "RS384" => &RSA_PKCS1_2048_8192_SHA384,
                "RS512" => &RSA_PKCS1_2048_8192_SHA512,
                _ => return false,
            };
            RsaPublicKeyComponents { n, e }
                .verify(params, signing_input, sig_bytes)
                .is_ok()
        }
        "ES256" | "ES384" => {
            if jwk.kty != "EC" {
                return false;
            }
            let (expected_crv, coord_len, verifier): (&str, usize, &dyn ring::signature::VerificationAlgorithm) =
                match alg {
                    "ES256" => ("P-256", 32, &ECDSA_P256_SHA256_FIXED),
                    "ES384" => ("P-384", 48, &ECDSA_P384_SHA384_FIXED),
                    _ => return false,
                };
            if jwk.crv.as_deref() != Some(expected_crv) {
                return false;
            }
            let (Some(x_b64), Some(y_b64)) = (&jwk.x, &jwk.y) else {
                return false;
            };
            let (Ok(x), Ok(y)) = (URL_SAFE_NO_PAD.decode(x_b64), URL_SAFE_NO_PAD.decode(y_b64))
            else {
                return false;
            };
            if x.len() != coord_len || y.len() != coord_len {
                return false;
            }
            let mut uncompressed = Vec::with_capacity(1 + coord_len * 2);
            uncompressed.push(0x04);
            uncompressed.extend_from_slice(&x);
            uncompressed.extend_from_slice(&y);
            UnparsedPublicKey::new(verifier, uncompressed)
                .verify(signing_input, sig_bytes)
                .is_ok()
        }
        "EdDSA" => {
            if jwk.kty != "OKP" || jwk.crv.as_deref() != Some("Ed25519") {
                return false;
            }
            let Some(x_b64) = &jwk.x else {
                return false;
            };
            let Ok(pk) = URL_SAFE_NO_PAD.decode(x_b64) else {
                return false;
            };
            UnparsedPublicKey::new(&ED25519, pk)
                .verify(signing_input, sig_bytes)
                .is_ok()
        }
        "ML-DSA-65" | "ML-DSA-87" => {
            if jwk.kty != "AKP" && jwk.kty != "ML-DSA" {
                return false;
            }
            let Some(pk_b64) = jwk.pub_key.as_ref().or(jwk.x.as_ref()) else {
                return false;
            };
            let Ok(pk) = URL_SAFE_NO_PAD.decode(pk_b64) else {
                return false;
            };
            if alg == "ML-DSA-65" {
                metrodeck_vault::verify_ml_dsa_65(&pk, signing_input, sig_bytes, b"")
            } else {
                metrodeck_vault::verify_ml_dsa_87(&pk, signing_input, sig_bytes, b"")
            }
        }
        _ => false,
    }
}

struct CachedJwks {
    fetched_at: Instant,
    keys: Vec<JwkKey>,
}

struct DaemonOidcVerifier {
    http: reqwest::Client,
    jwks_cache: RwLock<HashMap<String, CachedJwks>>,
}

static OIDC_VERIFIER: OnceLock<DaemonOidcVerifier> = OnceLock::new();

fn oidc_verifier() -> &'static DaemonOidcVerifier {
    OIDC_VERIFIER.get_or_init(|| DaemonOidcVerifier {
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new()),
        jwks_cache: RwLock::new(HashMap::new()),
    })
}

impl DaemonOidcVerifier {
    async fn fetch_jwks(&self, issuer_url: &str, force_refresh: bool) -> Result<Vec<JwkKey>, String> {
        let key = issuer_url.trim_end_matches('/').to_string();
        if !force_refresh {
            let cache = self.jwks_cache.read().await;
            if let Some(entry) = cache.get(&key) {
                if entry.fetched_at.elapsed() < JWKS_CACHE_TTL {
                    return Ok(entry.keys.clone());
                }
            }
        }

        let discovery_url = format!("{key}/.well-known/openid-configuration");
        let resp = self
            .http
            .get(&discovery_url)
            .send()
            .await
            .map_err(|e| format!("OIDC discovery failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("OIDC discovery HTTP {}", resp.status().as_u16()));
        }
        let doc: OidcDiscoveryDoc = resp
            .json()
            .await
            .map_err(|e| format!("invalid OIDC discovery JSON: {e}"))?;

        let jwks_resp = self
            .http
            .get(&doc.jwks_uri)
            .send()
            .await
            .map_err(|e| format!("JWKS fetch failed: {e}"))?;
        if !jwks_resp.status().is_success() {
            return Err(format!("JWKS endpoint HTTP {}", jwks_resp.status().as_u16()));
        }
        let jwks: JwksDocument = jwks_resp
            .json()
            .await
            .map_err(|e| format!("invalid JWKS JSON: {e}"))?;

        let mut cache = self.jwks_cache.write().await;
        cache.insert(
            key,
            CachedJwks {
                fetched_at: Instant::now(),
                keys: jwks.keys.clone(),
            },
        );
        Ok(jwks.keys)
    }

    async fn verify_rs256_jwt(
        &self,
        token: &str,
        issuer_url: &str,
        allowed_subs: &[String],
        allowed_emails: &[String],
    ) -> Result<(), (StatusCode, String)> {
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3 {
            return Err((StatusCode::UNAUTHORIZED, "malformed JWT".into()));
        }
        let header_bytes = URL_SAFE_NO_PAD
            .decode(parts[0])
            .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid JWT header encoding".into()))?;
        let payload_bytes = URL_SAFE_NO_PAD
            .decode(parts[1])
            .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid JWT payload encoding".into()))?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(parts[2])
            .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid JWT signature encoding".into()))?;

        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid JWT header JSON".into()))?;
        if !SUPPORTED_OIDC_ALGS.contains(&header.alg.as_str()) {
            return Err((
                StatusCode::UNAUTHORIZED,
                format!("unsupported JWT alg '{}'", header.alg),
            ));
        }

        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let mut keys = self
            .fetch_jwks(issuer_url, false)
            .await
            .map_err(|e| (StatusCode::UNAUTHORIZED, e))?;

        let verify_with_keys = |ks: &[JwkKey]| -> bool {
            ks.iter()
                .filter(|k| header.kid.is_none() || k.kid == header.kid)
                .any(|jwk| {
                    verify_jwk_signature(&header.alg, jwk, signing_input.as_bytes(), &sig_bytes)
                })
        };

        if !verify_with_keys(&keys) {
            // Key rotation retry: force-refresh JWKS once before rejecting
            if let Ok(fresh_keys) = self.fetch_jwks(issuer_url, true).await {
                keys = fresh_keys;
            }
            if !verify_with_keys(&keys) {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    format!("invalid {} JWT signature", header.alg),
                ));
            }
        }

        let claims: JwtClaims = serde_json::from_slice(&payload_bytes)
            .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid JWT claims JSON".into()))?;
        if claims.sub.trim().is_empty() {
            return Err((StatusCode::UNAUTHORIZED, "JWT missing 'sub' claim".into()));
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        if let Some(exp) = claims.exp {
            if now > exp + CLOCK_SKEW_SECS {
                return Err((StatusCode::UNAUTHORIZED, "JWT has expired".into()));
            }
        }

        let expected_iss = issuer_url.trim_end_matches('/');
        let actual_iss = claims.iss.as_deref().unwrap_or("").trim_end_matches('/');
        if !expected_iss.is_empty() && actual_iss != expected_iss {
            return Err((StatusCode::UNAUTHORIZED, "JWT issuer mismatch".into()));
        }

        let has_allowlist = !allowed_subs.is_empty() || !allowed_emails.is_empty();
        let sub_ok = allowed_subs.iter().any(|s| s == &claims.sub);
        let email_ok = claims
            .email
            .as_deref()
            .is_some_and(|em| allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(em)));
        if has_allowlist && !sub_ok && !email_ok {
            return Err((
                StatusCode::FORBIDDEN,
                "OIDC account is not authorized for this daemon".into(),
            ));
        }

        Ok(())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_bearer_or_query_token(req: &Request) -> Option<String> {
    if let Some(auth_val) = req.headers().get(header::AUTHORIZATION) {
        if let Ok(s) = auth_val.to_str() {
            let trimmed = s.trim();
            if let Some(tok) = trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
            {
                let clean = tok.trim();
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
            }
        }
    }
    // Support `?token=...` for browser WebSocket & EventSource SSE connections
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "token" && !v.is_empty() {
                    return Some(percent_decode(v));
                }
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_public_path(path: &str) -> bool {
    // Public health/OAuth callback + self-authenticated per-infra rotating lease endpoints
    // (which perform their own cryptographic verification of `mdk_iat_...` / `mdk_irt_...`).
    matches!(
        path,
        "/health"
            | "/api/v1/account/oauth/callback"
            | "/api/v1/infra-leases/rotate"
            | "/api/v1/infra-leases/whoami"
            | "/api/v1/infra-leases/secrets"
            | "/api/v1/infra-leases/secrets/resolve"
    )
}

fn auth_error_response(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "ok": false,
            "error": msg.into(),
            "status": status.as_u16(),
        })),
    )
        .into_response()
}

pub async fn daemon_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if state.config.auth_mode == InfraAuthMode::Disabled {
        return next.run(req).await;
    }
    if req.method() == Method::OPTIONS || is_public_path(req.uri().path()) {
        return next.run(req).await;
    }

    // Allow direct loopback requests (local MCP / CLI / git-credential-helper) unless reverse-proxied.
    let has_forwarded = req.headers().contains_key("x-forwarded-for");
    if !has_forwarded {
        if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
            if addr.ip().is_loopback() {
                return next.run(req).await;
            }
        }
    }

    let Some(token) = extract_bearer_or_query_token(&req) else {
        return auth_error_response(
            StatusCode::UNAUTHORIZED,
            "missing Authorization: Bearer token (or ?token=)",
        );
    };

    match state.config.auth_mode {
        InfraAuthMode::Disabled => next.run(req).await,
        InfraAuthMode::PairingToken => {
            let expected = state
                .config
                .pairing_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| crate::infra_registry::load_infra_token(&state, "local-pc"));
            match expected {
                Some(ref exp) if constant_time_eq(token.as_bytes(), exp.as_bytes()) => {
                    next.run(req).await
                }
                Some(_) => auth_error_response(StatusCode::UNAUTHORIZED, "invalid pairing token"),
                None => auth_error_response(
                    StatusCode::UNAUTHORIZED,
                    "daemon pairing token auth enabled but no token is configured",
                ),
            }
        }
        InfraAuthMode::Oidc => {
            // Also allow matching pairing token as an explicit machine-to-machine override if configured.
            if let Some(ref exp) = state
                .config
                .pairing_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if constant_time_eq(token.as_bytes(), exp.as_bytes()) {
                    return next.run(req).await;
                }
            }

            let issuer = state
                .config
                .oidc_issuer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("https://accounts.google.com");

            let mut allowed_subs = state.config.oidc_allowed_subs.clone();
            let mut allowed_emails = state.config.oidc_allowed_emails.clone();
            if allowed_subs.is_empty() && allowed_emails.is_empty() {
                // Fall back to the daemon's own linked SetupSyncProfile accounts
                let prof = crate::account_sync::get_or_init_profile(&state);
                for acct in prof.linked_accounts {
                    if !acct.subject.trim().is_empty() {
                        allowed_subs.push(acct.subject);
                    }
                    if let Some(em) = acct.email.filter(|s| !s.trim().is_empty()) {
                        allowed_emails.push(em);
                    }
                }
                if let Some(em) = prof.primary_email.filter(|s| !s.trim().is_empty()) {
                    if !allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(&em)) {
                        allowed_emails.push(em);
                    }
                }
            }

            match oidc_verifier()
                .verify_rs256_jwt(&token, issuer, &allowed_subs, &allowed_emails)
                .await
            {
                Ok(()) => next.run(req).await,
                Err((status, msg)) => auth_error_response(status, msg),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build_router, AppConfig};
    use metrodeck_store::Store;
    use axum::body::Body;
    use tower::ServiceExt;

    #[tokio::test]
    async fn pairing_token_auth_blocks_unauthenticated_and_accepts_bearer_and_query_token() {
        let tmp = std::env::temp_dir().join(format!("ae-auth-test-{}", uuid::Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::PairingToken,
            pairing_token: Some("secret-test-token-123".into()),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        let app = build_router(state);

        // /health is always public
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // /api/v1/projects without token -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // /api/v1/projects with wrong token -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::AUTHORIZATION, "Bearer wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // /api/v1/projects with valid Bearer token -> 200
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::AUTHORIZATION, "Bearer secret-test-token-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // /api/v1/projects with valid ?token= query param (WebSocket/SSE) -> 200
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects?token=secret-test-token-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn crypto_agile_jwk_verifier_supports_es256_eddsa_and_ml_dsa_65() {
        use ring::rand::SystemRandom;
        use ring::signature::{
            EcdsaKeyPair, Ed25519KeyPair, KeyPair as _, ECDSA_P256_SHA256_FIXED_SIGNING,
        };

        let rng = SystemRandom::new();
        let signing_input = b"eyJhbGciOiJFUzI1NiJ9.eyJzdWIiOiJ1c2VyLTEifQ";

        // 1. ES256 (ECDSA P-256)
        let ec_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let ec_kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, ec_pkcs8.as_ref(), &rng).unwrap();
        let ec_pub = ec_kp.public_key().as_ref();
        assert_eq!(ec_pub.len(), 65);
        let ec_jwk = JwkKey {
            kid: Some("ec-1".into()),
            kty: "EC".into(),
            alg: Some("ES256".into()),
            n: None,
            e: None,
            crv: Some("P-256".into()),
            x: Some(URL_SAFE_NO_PAD.encode(&ec_pub[1..33])),
            y: Some(URL_SAFE_NO_PAD.encode(&ec_pub[33..65])),
            pub_key: None,
        };
        let ec_sig = ec_kp.sign(&rng, signing_input).unwrap();
        assert!(verify_jwk_signature("ES256", &ec_jwk, signing_input, ec_sig.as_ref()));
        assert!(!verify_jwk_signature("ES384", &ec_jwk, signing_input, ec_sig.as_ref()));
        assert!(!verify_jwk_signature("none", &ec_jwk, signing_input, ec_sig.as_ref()));

        // 2. EdDSA (Ed25519)
        let ed_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let ed_kp = Ed25519KeyPair::from_pkcs8(ed_pkcs8.as_ref()).unwrap();
        let ed_jwk = JwkKey {
            kid: Some("ed-1".into()),
            kty: "OKP".into(),
            alg: Some("EdDSA".into()),
            n: None,
            e: None,
            crv: Some("Ed25519".into()),
            x: Some(URL_SAFE_NO_PAD.encode(ed_kp.public_key().as_ref())),
            y: None,
            pub_key: None,
        };
        let ed_sig = ed_kp.sign(signing_input);
        assert!(verify_jwk_signature("EdDSA", &ed_jwk, signing_input, ed_sig.as_ref()));
        assert!(!verify_jwk_signature("EdDSA", &ed_jwk, b"tampered", ed_sig.as_ref()));

        // 3. ML-DSA-65 (NIST FIPS 204 post-quantum AKP JWK)
        let pq_kp = metrodeck_vault::HybridSigningKeypair::generate().unwrap();
        let pq_vk = pq_kp.verifying_key();
        let pq_sig = pq_kp.sign_ml_dsa_65_raw(signing_input, b"").unwrap();
        let pq_jwk = JwkKey {
            kid: Some("pq-1".into()),
            kty: "AKP".into(),
            alg: Some("ML-DSA-65".into()),
            n: None,
            e: None,
            crv: None,
            x: None,
            y: None,
            pub_key: Some(URL_SAFE_NO_PAD.encode(&pq_vk.ml_dsa_65_pk)),
        };
        assert!(verify_jwk_signature("ML-DSA-65", &pq_jwk, signing_input, &pq_sig));
        assert!(!verify_jwk_signature("ML-DSA-65", &pq_jwk, b"tampered", &pq_sig));
        assert!(!verify_jwk_signature("ML-DSA-87", &pq_jwk, signing_input, &pq_sig));
    }
}
