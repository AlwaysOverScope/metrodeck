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
const JWKS_FORCE_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum JwtAudience {
    Single(String),
    Multiple(Vec<String>),
}

impl JwtAudience {
    fn contains(&self, expected: &str) -> bool {
        match self {
            JwtAudience::Single(s) => s == expected,
            JwtAudience::Multiple(list) => list.iter().any(|s| s == expected),
        }
    }
}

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
    aud: Option<JwtAudience>,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    nbf: Option<i64>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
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
    last_force_refresh: RwLock<HashMap<String, Instant>>,
}

static OIDC_VERIFIER: OnceLock<DaemonOidcVerifier> = OnceLock::new();

fn oidc_verifier() -> &'static DaemonOidcVerifier {
    OIDC_VERIFIER.get_or_init(|| DaemonOidcVerifier {
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new()),
        jwks_cache: RwLock::new(HashMap::new()),
        last_force_refresh: RwLock::new(HashMap::new()),
    })
}

fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" {
        return false;
    }
    matches!(
        parsed.host_str().map(|h| h.to_ascii_lowercase()).as_deref(),
        Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
    )
}

impl DaemonOidcVerifier {
    async fn fetch_jwks(&self, issuer_url: &str, force_refresh: bool) -> Result<Vec<JwkKey>, String> {
        let key = issuer_url.trim_end_matches('/').to_string();
        if !key.starts_with("https://") && !is_loopback_http_url(&key) {
            return Err("OIDC issuer_url must use https://".into());
        }
        if !force_refresh {
            let cache = self.jwks_cache.read().await;
            if let Some(entry) = cache.get(&key) {
                if entry.fetched_at.elapsed() < JWKS_CACHE_TTL {
                    return Ok(entry.keys.clone());
                }
            }
        } else {
            // Debounce forced JWKS refreshes so invalid JWT floods cannot amplify outbound traffic.
            let now = Instant::now();
            let mut last = self.last_force_refresh.write().await;
            if let Some(prev) = last.get(&key) {
                if now.duration_since(*prev) < JWKS_FORCE_REFRESH_COOLDOWN {
                    drop(last);
                    let cache = self.jwks_cache.read().await;
                    if let Some(entry) = cache.get(&key) {
                        return Ok(entry.keys.clone());
                    }
                    return Err("JWKS force-refresh rate-limited".into());
                }
            }
            last.insert(key.clone(), now);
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
        if !doc.jwks_uri.starts_with("https://") && !is_loopback_http_url(&doc.jwks_uri) {
            return Err("OIDC jwks_uri must use https://".into());
        }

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
        expected_audiences: &[String],
    ) -> Result<String, (StatusCode, String)> {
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
        validate_jwt_claims(
            &claims,
            issuer_url,
            allowed_subs,
            allowed_emails,
            expected_audiences,
        )?;
        Ok(claims.sub)
    }
}

/// Public Google OAuth Client ID for MetroDeck's hosted auth broker (`https://auth.metrodeck.app`).
/// Used as the default expected `aud` when `issuer_url == https://accounts.google.com` and no
/// custom `METRODECK_OIDC_AUDIENCE` / `GOOGLE_OAUTH_CLIENT_ID` / `--oidc-audience` override is set.
pub(crate) const DEFAULT_METRODECK_GOOGLE_CLIENT_ID: &str =
    "976143710117-kbnp4hmk6eotlvr370td6d06nulq1h14.apps.googleusercontent.com";

pub(crate) fn daemon_oidc_issuer(state: &AppState) -> &str {
    state
        .config
        .oidc_issuer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://accounts.google.com")
}

/// Resolve the effective expected OIDC audiences for the daemon (env + CLI/config + linked profile +
/// default MetroDeck Google OAuth Client ID when issuer is Google). Used identically by both
/// `daemon_auth_middleware` and `/health` readiness checks so misconfigurations are caught immediately.
pub(crate) fn daemon_effective_oidc_audiences(state: &AppState) -> Vec<String> {
    let issuer = daemon_oidc_issuer(state);
    let mut extra_audiences = state.config.oidc_audiences.clone();
    if extra_audiences.is_empty() {
        let prof = crate::account_sync::get_or_init_profile(state);
        for acct in prof.linked_accounts {
            if let Some(cid) = acct.oidc_client_id.filter(|s| !s.trim().is_empty()) {
                if !extra_audiences.iter().any(|a| a == &cid) {
                    extra_audiences.push(cid);
                }
            }
        }
    }
    resolve_expected_oidc_audiences(issuer, &configured_oidc_audiences(), &extra_audiences)
}

pub fn daemon_oidc_audience_configured(state: &AppState) -> bool {
    !daemon_effective_oidc_audiences(state).is_empty()
}

/// Shared cryptographic OIDC JWT verifier (signature via JWKS + `iss` + `aud` + `exp` + `nbf` +
/// `email_verified` + fail-closed allowlist). Returns the verified `sub` claim.
pub(crate) async fn verify_oidc_bearer_token(
    token: &str,
    issuer_url: &str,
    allowed_subs: &[String],
    allowed_emails: &[String],
    extra_audiences: &[String],
) -> Result<String, (StatusCode, String)> {
    let expected_audiences = resolve_expected_oidc_audiences(
        issuer_url,
        &configured_oidc_audiences(),
        extra_audiences,
    );
    oidc_verifier()
        .verify_rs256_jwt(
            token,
            issuer_url,
            allowed_subs,
            allowed_emails,
            &expected_audiences,
        )
        .await
}

fn resolve_expected_oidc_audiences(
    issuer_url: &str,
    env_audiences: &[String],
    extra_audiences: &[String],
) -> Vec<String> {
    let mut expected_audiences = Vec::new();
    for aud in env_audiences.iter().chain(extra_audiences.iter()) {
        let clean = aud.trim();
        if !clean.is_empty() && !expected_audiences.iter().any(|x| x == clean) {
            expected_audiences.push(clean.to_string());
        }
    }
    if expected_audiences.is_empty()
        && issuer_url
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case("https://accounts.google.com")
    {
        expected_audiences.push(DEFAULT_METRODECK_GOOGLE_CLIENT_ID.to_string());
    }
    expected_audiences
}

fn configured_oidc_audiences() -> Vec<String> {
    let mut out = Vec::new();
    for var in ["METRODECK_OIDC_AUDIENCE", "AE_OIDC_AUDIENCE", "GOOGLE_OAUTH_CLIENT_ID"] {
        if let Ok(raw) = std::env::var(var) {
            for part in raw.split(',') {
                let clean = part.trim();
                if !clean.is_empty() && !out.iter().any(|x| x == clean) {
                    out.push(clean.to_string());
                }
            }
        }
    }
    out
}

fn validate_jwt_claims(
    claims: &JwtClaims,
    issuer_url: &str,
    allowed_subs: &[String],
    allowed_emails: &[String],
    expected_audiences: &[String],
) -> Result<(), (StatusCode, String)> {
    if claims.sub.trim().is_empty() {
        return Err((StatusCode::UNAUTHORIZED, "JWT missing 'sub' claim".into()));
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    // Require `exp` claim so non-expiring tokens are never accepted.
    let exp = claims
        .exp
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "JWT missing required 'exp' claim".into()))?;
    if now > exp + CLOCK_SKEW_SECS {
        return Err((StatusCode::UNAUTHORIZED, "JWT has expired".into()));
    }
    if let Some(nbf) = claims.nbf {
        if now + CLOCK_SKEW_SECS < nbf {
            return Err((StatusCode::UNAUTHORIZED, "JWT not yet valid ('nbf')".into()));
        }
    }

    let expected_iss = issuer_url.trim_end_matches('/');
    let actual_iss = claims.iss.as_deref().unwrap_or("").trim_end_matches('/');
    if !expected_iss.is_empty() && actual_iss != expected_iss {
        return Err((StatusCode::UNAUTHORIZED, "JWT issuer mismatch".into()));
    }

    if expected_audiences.is_empty() {
        return Err((
            StatusCode::UNAUTHORIZED,
            "OIDC audience ('aud') is not configured — set METRODECK_OIDC_AUDIENCE or GOOGLE_OAUTH_CLIENT_ID"
                .into(),
        ));
    }
    let aud_ok = claims
        .aud
        .as_ref()
        .is_some_and(|aud| expected_audiences.iter().any(|exp_aud| aud.contains(exp_aud)));
    if !aud_ok {
        return Err((
            StatusCode::UNAUTHORIZED,
            "JWT audience ('aud') does not match configured client".into(),
        ));
    }

    // Fail closed when no allowlist subjects or emails are configured.
    let has_allowlist = !allowed_subs.is_empty() || !allowed_emails.is_empty();
    if !has_allowlist {
        return Err((
            StatusCode::FORBIDDEN,
            "OIDC allowlist is empty — configure allowed_subs, allowed_emails, or link an account"
                .into(),
        ));
    }

    let sub_ok = allowed_subs.iter().any(|s| s == &claims.sub);
    let email_ok = claims.email_verified == Some(true)
        && claims
            .email
            .as_deref()
            .is_some_and(|em| allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(em)));
    if !sub_ok && !email_ok {
        return Err((
            StatusCode::FORBIDDEN,
            "OIDC account is not authorized for this daemon".into(),
        ));
    }

    Ok(())
}

/// Extract `(lowercase_hostname, optional_explicit_port)` from a `Host` header value.
fn extract_host_and_port(host_header: &str) -> Option<(String, Option<u16>)> {
    let trimmed = host_header.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']')?;
        let host = ipv6.to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some((host, None));
        }
        let port = after.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        let h = host.to_ascii_lowercase();
        if h.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((h, Some(port)));
    }
    Some((trimmed.to_ascii_lowercase(), None))
}

/// Extract bare lowercase hostname from a `Host` header value (stripping optional `:port`).
fn extract_host_name(host_header: &str) -> String {
    extract_host_and_port(host_header)
        .map(|(h, _)| h)
        .unwrap_or_default()
}

fn is_loopback_hostname(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]" | "tauri.localhost"
    )
}

/// Returns true only for native Tauri desktop/mobile WebView origins, which regular web browser
/// pages on `http://localhost:*` or `https://*` cannot forge.
fn is_tauri_shell_origin(origin: &str) -> bool {
    matches!(
        origin.trim(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    )
}

/// Strict CORS / Origin allowlist to prevent malicious web pages from calling the local daemon.
pub fn is_allowed_origin(origin: &str, host_header: Option<&str>) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return false;
    }

    // 1. Tauri desktop / mobile WebView origins
    if is_tauri_shell_origin(trimmed) || trimmed == "capacitor://localhost" {
        return true;
    }

    // 2. Explicit operator allowlist via METRODECK_ALLOWED_ORIGINS (comma-separated)
    if let Ok(extra) = std::env::var("METRODECK_ALLOWED_ORIGINS") {
        if extra
            .split(',')
            .map(str::trim)
            .any(|o| !o.is_empty() && o.eq_ignore_ascii_case(trimmed))
        {
            return true;
        }
    }

    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = parsed.host_str() else {
        return false;
    };
    let origin_host_clean = origin_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();

    // 3. Loopback development & Tauri local origins
    if is_loopback_hostname(&origin_host_clean) {
        return true;
    }

    // 4. Same-host + exact-port origin (e.g. Web UI served from homelab LAN IP, Tailscale `*.ts.net`,
    //    or custom domain). Requiring matching port (and scheme for default ports 80/443) blocks
    //    cross-port attacks from unrelated services sharing the same LAN/Tailscale host.
    if let Some(req_host) = host_header {
        if let Some((req_host_clean, req_port)) = extract_host_and_port(req_host) {
            if !req_host_clean.is_empty() && req_host_clean == origin_host_clean {
                let port_matches = match req_port {
                    Some(443) => {
                        parsed.scheme() == "https" && parsed.port_or_known_default() == Some(443)
                    }
                    Some(80) => {
                        parsed.scheme() == "http" && parsed.port_or_known_default() == Some(80)
                    }
                    Some(p) => parsed.port_or_known_default() == Some(p),
                    None => parsed.port().is_none(),
                };
                if port_matches {
                    return true;
                }
            }
        }
    }

    false
}

/// Prevent DNS rebinding against direct loopback connections: reject unknown public `Host` headers.
fn is_allowed_loopback_host(host_header: &str, bind_addr: &str) -> bool {
    let host = extract_host_name(host_header);
    if host.is_empty() || is_loopback_hostname(&host) {
        return true;
    }
    let bind_host = extract_host_name(bind_addr);
    if !bind_host.is_empty() && bind_host != "0.0.0.0" && bind_host != "::" && host == bind_host {
        return true;
    }
    if let Ok(extra) = std::env::var("METRODECK_ALLOWED_HOSTS") {
        if extra
            .split(',')
            .map(str::trim)
            .any(|h| !h.is_empty() && h.eq_ignore_ascii_case(&host))
        {
            return true;
        }
    }
    false
}

/// Only streaming & WebSocket routes (where browser APIs cannot set custom Authorization headers)
/// may authenticate via `?token=` query parameters.
fn allows_query_token(path: &str) -> bool {
    path == "/api/v1/events/stream" || path.ends_with("/ws") || path.ends_with("/stream")
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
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
    // Support `?token=...` strictly for browser WebSocket & EventSource SSE endpoints
    // so credentials never leak in normal REST query strings or logs.
    if allows_query_token(req.uri().path()) {
        if let Some(query) = req.uri().query() {
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "token" && !v.is_empty() {
                        return Some(percent_decode(v));
                    }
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
            | "/api/v1/internal/git-credential"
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
    // 1. Always enforce Origin allowlist (blocks cross-origin browser attacks against localhost
    //    even in Disabled auth mode or on loopback connections).
    let host_header = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
    let origin_allowed = if let Some(origin_val) = req.headers().get(header::ORIGIN) {
        let allowed = origin_val
            .to_str()
            .map(|o| is_allowed_origin(o, host_header))
            .unwrap_or(false);
        if !allowed {
            return auth_error_response(
                StatusCode::FORBIDDEN,
                "cross-origin request blocked by daemon origin policy",
            );
        }
        true
    } else {
        false
    };

    // 1b. Block cross-site browser mutating requests via Sec-Fetch-Site unless the request
    //     carries an explicitly allowlisted Origin (e.g. Tauri Desktop WebView2 at
    //     `http://tauri.localhost` or a Tailscale web UI talking to a loopback/LAN daemon).
    if !origin_allowed && !matches!(req.method(), &Method::GET | &Method::HEAD | &Method::OPTIONS) {
        if let Some(sfs) = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
        {
            if sfs.trim().eq_ignore_ascii_case("cross-site") {
                return auth_error_response(
                    StatusCode::FORBIDDEN,
                    "cross-site mutating request blocked by Sec-Fetch-Site policy",
                );
            }
        }
    }

    // 2. Always enforce DNS-rebinding Host guard on direct loopback requests.
    let has_forwarded = req.headers().contains_key("x-forwarded-for")
        || req.headers().contains_key("x-forwarded-host")
        || req.headers().contains_key("forwarded")
        || req.headers().contains_key("x-real-ip")
        || req.headers().contains_key("cf-connecting-ip");
    let is_direct_loopback = !has_forwarded
        && req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|ConnectInfo(addr)| addr.ip().is_loopback());
    if is_direct_loopback {
        if let Some(h) = host_header {
            if !is_allowed_loopback_host(h, &state.config.bind_addr) {
                return auth_error_response(
                    StatusCode::FORBIDDEN,
                    "invalid Host header for loopback request",
                );
            }
        }
    }

    if state.config.auth_mode == InfraAuthMode::Disabled {
        return next.run(req).await;
    }
    if req.method() == Method::OPTIONS || is_public_path(req.uri().path()) {
        return next.run(req).await;
    }

    // Allow direct loopback requests from:
    //   1) Non-browser local clients (CLI / MCP / git-credential-helper) with no browser headers, OR
    //   2) The native Tauri desktop WebView (`tauri://localhost`, `http(s)://tauri.localhost`),
    //      whose Origin cannot be forged by regular browser tabs on `http://localhost:*` or `https://*`.
    // Browser requests from any other localhost/web origin or carrying `Sec-Fetch-Mode` without a
    // Tauri shell Origin MUST still present valid credentials when auth_mode != Disabled.
    let is_tauri_origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_tauri_shell_origin);
    let has_browser_headers = req.headers().contains_key(header::ORIGIN)
        || req.headers().contains_key("sec-fetch-mode");
    if is_direct_loopback && (!has_browser_headers || is_tauri_origin) {
        return next.run(req).await;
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

            let issuer = daemon_oidc_issuer(&state);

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

            let extra_audiences = daemon_effective_oidc_audiences(&state);

            match verify_oidc_bearer_token(
                &token,
                issuer,
                &allowed_subs,
                &allowed_emails,
                &extra_audiences,
            )
            .await
            {
                Ok(_) => next.run(req).await,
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

        // /api/v1/projects with ?token= query param -> 401 (query tokens restricted to SSE/WS)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects?token=secret-test-token-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // /api/v1/events/stream with valid ?token= query param -> 200
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/events/stream?token=secret-test-token-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Malicious cross-origin request -> 403 Forbidden
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::ORIGIN, "https://evil.example")
                    .header(header::AUTHORIZATION, "Bearer secret-test-token-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Tauri desktop WebView origin -> allowed (200)
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::ORIGIN, "http://tauri.localhost")
                    .header(header::AUTHORIZATION, "Bearer secret-test-token-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn jwt_claims_validation_enforces_exp_aud_allowlist_and_email_verified() {
        let future_exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 600;
        let base = JwtClaims {
            sub: "user-123".into(),
            iss: Some("https://accounts.google.com".into()),
            aud: Some(JwtAudience::Single("metrodeck-client-id".into())),
            exp: Some(future_exp),
            nbf: None,
            email: Some("owner@example.com".into()),
            email_verified: Some(true),
        };

        // Valid claims pass
        assert!(validate_jwt_claims(
            &base,
            "https://accounts.google.com",
            &[],
            &["owner@example.com".into()],
            &["metrodeck-client-id".into()],
        )
        .is_ok());

        // Missing exp is rejected
        let no_exp = JwtClaims { exp: None, ..JwtClaims {
            sub: base.sub.clone(),
            iss: base.iss.clone(),
            aud: Some(JwtAudience::Single("metrodeck-client-id".into())),
            exp: None,
            nbf: None,
            email: base.email.clone(),
            email_verified: Some(true),
        }};
        assert_eq!(
            validate_jwt_claims(
                &no_exp,
                "https://accounts.google.com",
                &["user-123".into()],
                &[],
                &["test-aud".to_string()],
            )
            .unwrap_err()
            .0,
            StatusCode::UNAUTHORIZED
        );

        // Empty allowlist fails closed (403)
        assert_eq!(
            validate_jwt_claims(
                &base,
                "https://accounts.google.com",
                &[],
                &[],
                &["metrodeck-client-id".into()],
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );

        // Wrong audience is rejected (401)
        assert_eq!(
            validate_jwt_claims(
                &base,
                "https://accounts.google.com",
                &["user-123".into()],
                &[],
                &["other-client-id".into()],
            )
            .unwrap_err()
            .0,
            StatusCode::UNAUTHORIZED
        );

        // Unverified Google email is rejected when matching by email
        let unverified = JwtClaims {
            sub: "other-sub".into(),
            iss: Some("https://accounts.google.com".into()),
            aud: Some(JwtAudience::Single("metrodeck-client-id".into())),
            exp: Some(future_exp),
            nbf: None,
            email: Some("owner@example.com".into()),
            email_verified: Some(false),
        };
        assert_eq!(
            validate_jwt_claims(
                &unverified,
                "https://accounts.google.com",
                &[],
                &["owner@example.com".into()],
                &["metrodeck-client-id".into()],
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn origin_and_loopback_host_guards_block_untrusted_origins_and_dns_rebinding() {
        assert!(is_allowed_origin("http://tauri.localhost", None));
        assert!(is_allowed_origin("https://tauri.localhost", None));
        assert!(is_allowed_origin("tauri://localhost", None));
        assert!(is_allowed_origin("http://127.0.0.1:5173", None));
        assert!(is_allowed_origin("https://homelab.tail123.ts.net", Some("homelab.tail123.ts.net")));
        assert!(!is_allowed_origin("https://evil.example", Some("127.0.0.1:8420")));
        assert!(!is_allowed_origin("null", Some("127.0.0.1:8420")));

        assert!(is_allowed_loopback_host("127.0.0.1:8420", "127.0.0.1:8420"));
        assert!(is_allowed_loopback_host("localhost:8420", "127.0.0.1:8420"));
        assert!(!is_allowed_loopback_host("rebind.attacker.example:8420", "127.0.0.1:8420"));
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
        let ec_pub = ec_kp.public_key().as_ref(); // 0x04 || x(32) || y(32)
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
        // Cross-alg confusion blocked
        assert!(!verify_jwk_signature("ML-DSA-87", &pq_jwk, signing_input, &pq_sig));
    }

    #[tokio::test]
    async fn disabled_auth_mode_still_blocks_untrusted_origin_and_dns_rebinding() {
        use axum::body::Body;
        use axum::extract::ConnectInfo;
        use axum::http::Request;
        use std::net::SocketAddr;
        use tower::ServiceExt;

        let tmp = std::env::temp_dir().join(format!("ae-auth-disabled-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = AppConfig {
            bind_addr: "127.0.0.1:8420".into(),
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::Disabled,
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        let app = build_router(state);

        // 1. Untrusted web origin is blocked with 403 even when auth_mode == Disabled
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::HOST, "127.0.0.1:8420")
                    .header(header::ORIGIN, "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 2. Opaque `Origin: null` (sandboxed iframe / data URL) is blocked
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::HOST, "127.0.0.1:8420")
                    .header(header::ORIGIN, "null")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 3. DNS-rebinding attack against loopback (`Host: attacker.example:8420`) is blocked
        let mut rebind_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "attacker.example:8420")
            .body(Body::empty())
            .unwrap();
        rebind_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54321))));
        let resp = app.clone().oneshot(rebind_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 4. Trusted Tauri desktop origin + valid loopback Host succeeds
        let mut ok_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "127.0.0.1:8420")
            .header(header::ORIGIN, "http://tauri.localhost")
            .body(Body::empty())
            .unwrap();
        ok_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54322))));
        let resp = app.clone().oneshot(ok_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. Direct unit assertions on is_allowed_origin
        assert!(is_allowed_origin("http://localhost:5173", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("tauri://localhost", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("https://tauri.localhost", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("https://deck.myhomelab.ts.net", Some("deck.myhomelab.ts.net")));
        assert!(!is_allowed_origin("https://evil.example", Some("deck.myhomelab.ts.net")));
        assert!(!is_allowed_origin("null", Some("127.0.0.1:8420")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn security_hardening_checks_loopback_url_oidc_fail_closed_sec_fetch_and_forwarded_headers() {
        // 1. is_loopback_http_url exact host check blocks prefix spoofing
        assert!(is_loopback_http_url("http://localhost:8080/jwks"));
        assert!(is_loopback_http_url("http://127.0.0.1:8080/jwks"));
        assert!(is_loopback_http_url("http://[::1]:8080/jwks"));
        assert!(!is_loopback_http_url("http://localhost.evil.com/jwks"));
        assert!(!is_loopback_http_url("http://127.0.0.1.evil.com/jwks"));
        assert!(!is_loopback_http_url("https://localhost:8080/jwks"));

        // 2. OIDC fails closed on empty expected_audiences and requires email_verified=true for ALL issuers
        let future_exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 600;
        let non_google_unverified = JwtClaims {
            sub: "user-999".into(),
            iss: Some("https://idp.corp.example".into()),
            aud: Some(JwtAudience::Single("corp-client".into())),
            exp: Some(future_exp),
            nbf: None,
            email: Some("owner@corp.example".into()),
            email_verified: None,
        };
        assert_eq!(
            validate_jwt_claims(
                &non_google_unverified,
                "https://idp.corp.example",
                &["user-999".into()],
                &[],
                &[],
            )
            .unwrap_err()
            .0,
            StatusCode::UNAUTHORIZED
        );
        // Email match fails when email_verified is None even for non-Google issuer
        assert_eq!(
            validate_jwt_claims(
                &non_google_unverified,
                "https://idp.corp.example",
                &[],
                &["owner@corp.example".into()],
                &["corp-client".into()],
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        // sub-matched account still succeeds when email_verified is absent
        assert!(validate_jwt_claims(
            &non_google_unverified,
            "https://idp.corp.example",
            &["user-999".into()],
            &[],
            &["corp-client".into()],
        )
        .is_ok());

        // 3. Sec-Fetch-Site, x-real-ip, cf-connecting-ip, and /api/v1/internal/git-credential
        let tmp = std::env::temp_dir().join(format!("ae-auth-sec-{}", uuid::Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::PairingToken,
            pairing_token: Some("tok-sec-123".into()),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        let app = build_router(state);

        // Sec-Fetch-Site: cross-site without allowlisted Origin blocks mutating POST
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/projects")
                    .header("sec-fetch-site", "cross-site")
                    .header(header::AUTHORIZATION, "Bearer tok-sec-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Sec-Fetch-Site: cross-site WITH explicitly allowlisted Tauri Origin passes origin/CSRF check
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/sync")
                    .header(header::ORIGIN, "http://tauri.localhost")
                    .header("sec-fetch-site", "cross-site")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer tok-sec-123")
                    .body(Body::from(r#"{"client_id":"desktop","after_seq":0,"limit":10,"commands":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Sec-Fetch-Site: cross-site does not block GET
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/projects")
                    .header("sec-fetch-site", "cross-site")
                    .header(header::AUTHORIZATION, "Bearer tok-sec-123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // x-real-ip and cf-connecting-ip disable direct loopback bypass -> 401
        for hdr in ["x-real-ip", "cf-connecting-ip"] {
            let mut req = Request::builder()
                .uri("/api/v1/projects")
                .header(hdr, "203.0.113.10")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55555))));
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "header {hdr} must block loopback bypass");
        }

        assert!(is_public_path("/api/v1/internal/git-credential"));

        // SRV-R2-C2: Direct loopback WITH browser Origin or Sec-Fetch-Mode requires auth when enabled
        let mut browser_origin_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "127.0.0.1:8420")
            .header(header::ORIGIN, "http://localhost:5173")
            .body(Body::empty())
            .unwrap();
        browser_origin_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55556))));
        let resp = app.clone().oneshot(browser_origin_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let mut browser_fetch_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "127.0.0.1:8420")
            .header("sec-fetch-mode", "cors")
            .body(Body::empty())
            .unwrap();
        browser_fetch_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55557))));
        let resp = app.clone().oneshot(browser_fetch_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Non-browser local CLI/MCP direct loopback without Origin/Sec-Fetch-Mode still succeeds
        let mut cli_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "127.0.0.1:8420")
            .body(Body::empty())
            .unwrap();
        cli_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55558))));
        let resp = app.clone().oneshot(cli_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Native Tauri desktop WebView on direct loopback succeeds (browser tabs cannot forge tauri://localhost),
        // while proxied/remote requests carrying a spoofed Tauri Origin still require valid credentials.
        for tauri_origin in ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"] {
            let mut tauri_local = Request::builder()
                .uri("/api/v1/projects")
                .header(header::HOST, "127.0.0.1:8420")
                .header(header::ORIGIN, tauri_origin)
                .header("sec-fetch-mode", "cors")
                .body(Body::empty())
                .unwrap();
            tauri_local
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55559))));
            let resp = app.clone().oneshot(tauri_local).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "local Tauri origin {tauri_origin} should succeed");

            let mut tauri_remote = Request::builder()
                .uri("/api/v1/projects")
                .header(header::HOST, "homelab.ts.net:8420")
                .header(header::ORIGIN, tauri_origin)
                .header("sec-fetch-mode", "cors")
                .body(Body::empty())
                .unwrap();
            tauri_remote
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([100, 70, 189, 55], 55560))));
            let resp = app.clone().oneshot(tauri_remote).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "remote Tauri origin {tauri_origin} must still require auth"
            );
        }

        // SRV-R2-C2: Same-host cross-port Origin on LAN/Tailscale is blocked
        assert!(is_allowed_origin("http://homelab.ts.net:8420", Some("homelab.ts.net:8420")));
        assert!(!is_allowed_origin("http://homelab.ts.net:3000", Some("homelab.ts.net:8420")));
        assert!(!is_allowed_origin("http://homelab.ts.net:3000", Some("homelab.ts.net")));
        assert!(!is_allowed_origin("http://homelab.ts.net:443", Some("homelab.ts.net:443")));

        // SRV-R2-C2: Private Network Access preflight omits Allow-Private-Network for untrusted Origin
        let evil_pna = Request::builder()
            .method(Method::OPTIONS)
            .uri("/api/v1/sync")
            .header(header::ORIGIN, "https://evil.example")
            .header("access-control-request-method", "POST")
            .header("access-control-request-private-network", "true")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(evil_pna).await.unwrap();
        assert!(
            resp.headers()
                .get("access-control-allow-private-network")
                .is_none(),
            "untrusted origin must not receive Access-Control-Allow-Private-Network"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_expected_oidc_audiences_defaults_to_metrodeck_google_client_and_fails_closed_for_custom_idps() {
        // Google issuer with no overrides defaults to MetroDeck's public Google OAuth Client ID
        assert_eq!(
            resolve_expected_oidc_audiences("https://accounts.google.com", &[], &[]),
            vec![DEFAULT_METRODECK_GOOGLE_CLIENT_ID.to_string()]
        );
        assert_eq!(
            resolve_expected_oidc_audiences("https://accounts.google.com/", &[], &[]),
            vec![DEFAULT_METRODECK_GOOGLE_CLIENT_ID.to_string()]
        );

        // Explicit env or config overrides replace the default rather than widening it
        assert_eq!(
            resolve_expected_oidc_audiences(
                "https://accounts.google.com",
                &["custom-google-client.apps.googleusercontent.com".into()],
                &[],
            ),
            vec!["custom-google-client.apps.googleusercontent.com".to_string()]
        );
        assert_eq!(
            resolve_expected_oidc_audiences(
                "https://accounts.google.com",
                &[],
                &["config-client.apps.googleusercontent.com".into()],
            ),
            vec!["config-client.apps.googleusercontent.com".to_string()]
        );

        // Non-Google issuers remain strictly fail-closed when unconfigured
        assert!(resolve_expected_oidc_audiences("https://idp.corp.example", &[], &[]).is_empty());

        // Validate claims against resolved default Google audience: accepts MetroDeck client, rejects third-party Google app
        let future_exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 600;
        let google_default_aud =
            resolve_expected_oidc_audiences("https://accounts.google.com", &[], &[]);
        let metrodeck_google_claims = JwtClaims {
            sub: "111711769917431407201".into(),
            iss: Some("https://accounts.google.com".into()),
            aud: Some(JwtAudience::Single(DEFAULT_METRODECK_GOOGLE_CLIENT_ID.into())),
            exp: Some(future_exp),
            nbf: None,
            email: Some("owner@gmail.com".into()),
            email_verified: Some(true),
        };
        assert!(validate_jwt_claims(
            &metrodeck_google_claims,
            "https://accounts.google.com",
            &["111711769917431407201".into()],
            &[],
            &google_default_aud,
        )
        .is_ok());

        let third_party_google_claims = JwtClaims {
            aud: Some(JwtAudience::Single("other-app.apps.googleusercontent.com".into())),
            ..metrodeck_google_claims
        };
        assert_eq!(
            validate_jwt_claims(
                &third_party_google_claims,
                "https://accounts.google.com",
                &["111711769917431407201".into()],
                &[],
                &google_default_aud,
            )
            .unwrap_err()
            .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn health_endpoint_reports_oidc_audience_readiness_for_google_and_custom_idps() {
        let tmp = std::env::temp_dir().join(format!("ae-oidc-health-{}", uuid::Uuid::now_v7().simple()));
        let google_cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("google.db"),
            auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: Some("https://accounts.google.com".into()),
            oidc_allowed_subs: vec!["111711769917431407201".into()],
            ..AppConfig::default()
        };
        let app = build_router(AppState::new(google_cfg, Store::open_in_memory().unwrap()));
        let resp = app
            .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 64).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["auth_mode"], "oidc");
        assert_eq!(json["oidc_audience_configured"], true);

        let custom_cfg = AppConfig {
            credentials_dir: tmp.join("credentials2"),
            workspaces_dir: tmp.join("workspaces2"),
            db_path: tmp.join("custom.db"),
            auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: Some("https://idp.corp.example".into()),
            oidc_allowed_subs: vec!["user-1".into()],
            ..AppConfig::default()
        };
        let app2 = build_router(AppState::new(custom_cfg, Store::open_in_memory().unwrap()));
        let resp2 = app2
            .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body2 = axum::body::to_bytes(resp2.into_body(), 1024 * 64).await.unwrap();
        let json2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
        assert_eq!(json2["auth_mode"], "oidc");
        // Only false when no ambient METRODECK_OIDC_AUDIENCE/AE_OIDC_AUDIENCE/GOOGLE_OAUTH_CLIENT_ID is set in test env
        if configured_oidc_audiences().is_empty() {
            assert_eq!(json2["oidc_audience_configured"], false);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
