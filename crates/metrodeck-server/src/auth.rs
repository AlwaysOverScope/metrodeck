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
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use metrodeck_protocol::InfraAuthMode;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{
    RsaPublicKeyComponents, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED,
    ED25519, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA512,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
const JWKS_CACHE_TTL: Duration = Duration::from_secs(3600);
const JWKS_STALE_ON_ERROR_MAX: Duration = Duration::from_secs(24 * 3600);
const JWKS_ERROR_BACKOFF: Duration = Duration::from_secs(60);
const JWKS_FORCE_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);

pub const DEVICE_ACCESS_PREFIX: &str = "mdk_ds_";
pub const DEVICE_REFRESH_PREFIX: &str = "mdk_dr_";
const DEVICE_ACCESS_TTL_SECS: i64 = 24 * 3600; // 24 hours
const DEVICE_REFRESH_TTL_SECS: i64 = 30 * 24 * 3600; // 30 days sliding
const DEVICE_SESSION_MAX_AGE_SECS: i64 = 90 * 24 * 3600; // 90 days absolute ceiling
const MAX_DEVICE_SESSIONS_PER_DAEMON: usize = 32;

/// Verified identity attached to request extensions after OIDC JWT or device-session authentication.
#[derive(Debug, Clone)]
pub struct VerifiedOidcIdentity {
    pub sub: String,
    pub email: Option<String>,
    pub from_device_session: bool,
    pub expires_at: Option<i64>,
    pub device_session_id: Option<String>,
}

/// Verified operator authentication context attached by `daemon_auth_middleware` whenever
/// the caller authenticated with a valid PairingToken, OIDC JWT, or device-session token.
#[derive(Debug, Clone)]
pub struct VerifiedOperatorAuth {
    pub method: &'static str,
}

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
    next_retry_at: Option<Instant>,
}

impl CachedJwks {
    fn is_fresh_or_in_error_backoff(&self, now: Instant) -> bool {
        let age = now.saturating_duration_since(self.fetched_at);
        if age < JWKS_CACHE_TTL {
            return true;
        }
        age < JWKS_STALE_ON_ERROR_MAX
            && self.next_retry_at.is_some_and(|retry_at| now < retry_at)
    }
}

/// Security (SRV-R6-M2): DNS resolver for non-loopback OIDC issuers that blocks all cloud
/// metadata/special IPs AND blocks DNS-to-loopback steering (`127.0.0.0/8`, `::1`,
/// `::ffff:127.0.0.0/104`, `localhost`, `*.localhost`), while still permitting self-hosted
/// LAN/Tailscale OIDC IdPs.
#[derive(Debug, Clone)]
struct NonLoopbackOidcResolver;

fn is_loopback_ip_any(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

impl NonLoopbackOidcResolver {
    fn check_ip(ip: std::net::IpAddr) -> Result<(), String> {
        if crate::net_security::is_metadata_or_special_ip(ip) {
            return Err(format!(
                "OIDC SSRF guard blocked metadata/special IP '{ip}'"
            ));
        }
        if is_loopback_ip_any(ip) {
            return Err(format!(
                "OIDC SSRF guard blocked resolved loopback IP '{ip}' for non-loopback issuer"
            ));
        }
        Ok(())
    }
}

impl reqwest::dns::Resolve for NonLoopbackOidcResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let bare = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if crate::net_security::is_blocked_metadata_hostname(&bare)
                || bare == "localhost"
                || bare.ends_with(".localhost")
            {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("OIDC SSRF guard blocked hostname '{bare}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
                Self::check_ip(ip).map_err(|msg| {
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        msg,
                    )) as Box<dyn std::error::Error + Send + Sync>
                })?;
                let addrs: reqwest::dns::Addrs =
                    Box::new(std::iter::once(SocketAddr::new(ip, 0)));
                return Ok(addrs);
            }
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if resolved.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS resolution returned no addresses for '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &resolved {
                Self::check_ip(addr.ip()).map_err(|msg| {
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        msg,
                    )) as Box<dyn std::error::Error + Send + Sync>
                })?;
            }
            let addrs: reqwest::dns::Addrs = Box::new(resolved.into_iter());
            Ok(addrs)
        })
    }
}

fn build_non_loopback_oidc_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(std::sync::Arc::new(NonLoopbackOidcResolver))
        .build()
        .map_err(|e| format!("non-loopback OIDC http client build failed: {e}"))
}

struct DaemonOidcVerifier {
    http_loopback: Option<reqwest::Client>,
    http_non_loopback: Option<reqwest::Client>,
    jwks_cache: RwLock<HashMap<String, CachedJwks>>,
    last_force_refresh: RwLock<HashMap<String, Instant>>,
    fetch_gate: tokio::sync::Mutex<()>,
}

static OIDC_VERIFIER: OnceLock<DaemonOidcVerifier> = OnceLock::new();

fn oidc_verifier() -> &'static DaemonOidcVerifier {
    OIDC_VERIFIER.get_or_init(|| DaemonOidcVerifier {
        // Security (SRV-R5-H3 & SRV-R6-M2): Never fall back to a bare `reqwest::Client::new()`
        // without redirect blocking and SSRF DNS guards, and enforce a non-loopback resolver
        // whenever `!issuer_is_loopback` to block DNS-to-loopback steering.
        http_loopback: crate::net_security::build_lan_http_client(Duration::from_secs(5), false)
            .ok(),
        http_non_loopback: build_non_loopback_oidc_http_client(Duration::from_secs(5)).ok(),
        jwks_cache: RwLock::new(HashMap::new()),
        last_force_refresh: RwLock::new(HashMap::new()),
        fetch_gate: tokio::sync::Mutex::new(()),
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

fn is_loopback_url_host(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(is_loopback_ip_any)
}

/// Security (SRV-R5-H3): Pre-validate OIDC discovery and JWKS URLs with `validate_outbound_http_url`
/// before handing them to `reqwest` (since `hyper-util` skips custom DNS resolvers for literal IP URLs).
/// Loopback hosts are permitted ONLY when `allow_loopback` is true (i.e. localhost test issuers).
fn validate_oidc_outbound_url(
    label: &str,
    raw: &str,
    allow_loopback: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("https://") && !(allow_loopback && is_loopback_http_url(trimmed)) {
        return Err(format!("OIDC {label} must use https://"));
    }
    crate::extensions::validate_outbound_http_url(trimmed, &[])
        .map_err(|e| format!("invalid OIDC {label}: {e}"))?;
    if !allow_loopback && is_loopback_url_host(trimmed) {
        return Err(format!(
            "OIDC {label} cannot target loopback host for non-loopback issuer"
        ));
    }
    Ok(trimmed.to_string())
}

impl DaemonOidcVerifier {
    async fn fetch_jwks_from_upstream(
        &self,
        key: &str,
        issuer_is_loopback: bool,
    ) -> Result<Vec<JwkKey>, String> {
        let http = if issuer_is_loopback {
            self.http_loopback.as_ref()
        } else {
            self.http_non_loopback.as_ref()
        }
        .ok_or_else(|| "hardened OIDC HTTP client unavailable".to_string())?;

        let discovery_url = format!("{key}/.well-known/openid-configuration");
        validate_oidc_outbound_url("discovery_url", &discovery_url, issuer_is_loopback)?;
        let resp = http
            .get(&discovery_url)
            .send()
            .await
            .map_err(|e| format!("OIDC discovery failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("OIDC discovery HTTP {}", resp.status().as_u16()));
        }
        let disc_bytes = crate::net_security::read_bounded_response_bytes(resp, 512 * 1024)
            .await
            .map_err(|e| format!("OIDC discovery body invalid: {e}"))?;
        let doc: OidcDiscoveryDoc = serde_json::from_slice(&disc_bytes)
            .map_err(|e| format!("invalid OIDC discovery JSON: {e}"))?;
        let validated_jwks_uri =
            validate_oidc_outbound_url("jwks_uri", &doc.jwks_uri, issuer_is_loopback)?;

        let jwks_resp = http
            .get(&validated_jwks_uri)
            .send()
            .await
            .map_err(|e| format!("JWKS fetch failed: {e}"))?;
        if !jwks_resp.status().is_success() {
            return Err(format!("JWKS endpoint HTTP {}", jwks_resp.status().as_u16()));
        }
        let jwks_bytes = crate::net_security::read_bounded_response_bytes(jwks_resp, 512 * 1024)
            .await
            .map_err(|e| format!("JWKS response body invalid: {e}"))?;
        let jwks: JwksDocument = serde_json::from_slice(&jwks_bytes)
            .map_err(|e| format!("invalid JWKS JSON: {e}"))?;
        Ok(jwks.keys)
    }

    async fn fetch_jwks(&self, issuer_url: &str, force_refresh: bool) -> Result<Vec<JwkKey>, String> {
        let key = issuer_url.trim_end_matches('/').to_string();
        let issuer_is_loopback = is_loopback_url_host(&key);
        validate_oidc_outbound_url("issuer_url", &key, issuer_is_loopback)?;
        if !force_refresh {
            let now = Instant::now();
            let cache = self.jwks_cache.read().await;
            if let Some(entry) = cache.get(&key) {
                if entry.is_fresh_or_in_error_backoff(now) {
                    return Ok(entry.keys.clone());
                }
            }
        }

        // Single-flight gate so concurrent requests never stampede upstream OIDC discovery/JWKS.
        let _gate = self.fetch_gate.lock().await;
        if !force_refresh {
            let now = Instant::now();
            let cache = self.jwks_cache.read().await;
            if let Some(entry) = cache.get(&key) {
                if entry.is_fresh_or_in_error_backoff(now) {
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

        match self.fetch_jwks_from_upstream(&key, issuer_is_loopback).await {
            Ok(keys) => {
                let mut cache = self.jwks_cache.write().await;
                cache.insert(
                    key,
                    CachedJwks {
                        fetched_at: Instant::now(),
                        keys: keys.clone(),
                        next_retry_at: None,
                    },
                );
                Ok(keys)
            }
            Err(err) => {
                // Stale-on-error grace: during transient internet/DNS outages on a homelab,
                // serve previously verified JWKS (up to 24h old) and apply a 60s retry backoff
                // so requests return cached keys in <1ms without serially blocking on `fetch_gate`.
                let mut cache = self.jwks_cache.write().await;
                if let Some(entry) = cache.get_mut(&key) {
                    let now = Instant::now();
                    let age = now.saturating_duration_since(entry.fetched_at);
                    if age < JWKS_STALE_ON_ERROR_MAX {
                        entry.next_retry_at = Some(now + JWKS_ERROR_BACKOFF);
                        tracing::warn!(
                            issuer = %key,
                            error = %err,
                            age_secs = age.as_secs(),
                            retry_after_secs = JWKS_ERROR_BACKOFF.as_secs(),
                            "OIDC JWKS upstream fetch failed; serving stale cached JWKS within 24h grace"
                        );
                        return Ok(entry.keys.clone());
                    }
                }
                Err(err)
            }
        }
    }

    async fn verify_rs256_jwt(
        &self,
        token: &str,
        issuer_url: &str,
        allowed_subs: &[String],
        allowed_emails: &[String],
        expected_audiences: &[String],
    ) -> Result<VerifiedOidcIdentity, (StatusCode, String)> {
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
        Ok(VerifiedOidcIdentity {
            sub: claims.sub,
            email: claims.email,
            from_device_session: false,
            expires_at: claims.exp,
            device_session_id: None,
        })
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
///
/// Cached per `AppState` keyed by `store.system_settings_version()` so `GET /health` and every
/// authenticated request avoid SQLite locking and disk vault reads on the hot path.
pub(crate) fn daemon_effective_oidc_audiences(state: &AppState) -> Vec<String> {
    let settings_ver = state.store.system_settings_version();
    if let Ok(guard) = state.oidc_audiences_cache.read() {
        if let Some((cached_ver, ref auds)) = *guard {
            if cached_ver == settings_ver {
                return auds.clone();
            }
        }
    }

    let issuer = daemon_oidc_issuer(state);
    let mut extra_audiences = state.config.oidc_audiences.clone();
    if extra_audiences.is_empty() {
        let local_cfg = crate::infra_registry::get_local_infra_config(state);
        if let Some(ref oidc) = local_cfg.oidc {
            let cid = oidc.client_id.trim();
            if !cid.is_empty() && cid != "metrodeck-client" && !extra_audiences.iter().any(|a| a == cid) {
                extra_audiences.push(cid.to_string());
            }
            if let Some(ref aud) = oidc.audience {
                let a = aud.trim();
                if !a.is_empty() && !extra_audiences.iter().any(|x| x == a) {
                    extra_audiences.push(a.to_string());
                }
            }
        }
        // Read the stored profile directly (never calling `get_or_init_profile` which scans
        // vault files on disk via `has_account_vault_token` for every linked account).
        if let Ok(Some(prof)) = state
            .store
            .get_system_setting::<metrodeck_protocol::SetupSyncProfile>(
                crate::account_sync::PROFILE_SETTING_KEY,
            )
        {
            for acct in prof.linked_accounts {
                if let Some(cid) = acct.oidc_client_id.filter(|s| !s.trim().is_empty()) {
                    if !extra_audiences.iter().any(|a| a == &cid) {
                        extra_audiences.push(cid);
                    }
                }
            }
        }
    }
    let resolved =
        resolve_expected_oidc_audiences(issuer, &configured_oidc_audiences(), &extra_audiences);
    if let Ok(mut guard) = state.oidc_audiences_cache.write() {
        *guard = Some((settings_ver, resolved.clone()));
    }
    resolved
}

pub fn daemon_oidc_audience_configured(state: &AppState) -> bool {
    !daemon_effective_oidc_audiences(state).is_empty()
}

/// Returns `true` if `token` is a 3-segment JWT whose `exp` claim is within 30s of expiry or already expired.
/// Non-JWT strings (or JWTs without an `exp` claim) return `false`.
pub(crate) fn jwt_is_expired(token: &str) -> bool {
    let mut parts = token.trim().split('.');
    let (Some(_h), Some(payload_b64), Some(_s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload_b64.trim_end_matches('=')) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(exp) = val.get("exp").and_then(|v| v.as_i64()) else {
        return false;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    now >= exp.saturating_sub(30)
}

static LATEST_VERIFIED_OIDC_JWT: OnceLock<Mutex<Option<(String, String)>>> = OnceLock::new();

/// Cache the latest cryptographically verified OIDC JWT in memory (keyed by issuer) so
/// daemon -> infra control-plane requests automatically self-heal when the daemon's own
/// vaulted refresh token has expired or been rotated.
pub(crate) fn record_verified_oidc_jwt(issuer: &str, token: &str) {
    let clean_tok = token.trim();
    if clean_tok.split('.').count() != 3 || jwt_is_expired(clean_tok) {
        return;
    }
    let norm_iss = issuer.trim().trim_end_matches('/').to_ascii_lowercase();
    let lock = LATEST_VERIFIED_OIDC_JWT.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some((norm_iss, clean_tok.to_string()));
    }
}

/// Return the latest in-memory verified OIDC JWT if it is still non-expired and matches `expected_issuer`.
pub(crate) fn latest_verified_oidc_jwt(expected_issuer: Option<&str>) -> Option<String> {
    let lock = LATEST_VERIFIED_OIDC_JWT.get_or_init(|| Mutex::new(None));
    let guard = lock.lock().ok()?;
    let (iss, tok) = guard.as_ref()?;
    if jwt_is_expired(tok) {
        return None;
    }
    if let Some(exp_iss) = expected_issuer
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let norm_exp = exp_iss.trim_end_matches('/').to_ascii_lowercase();
        if !norm_exp.is_empty() && iss != &norm_exp {
            return None;
        }
    }
    Some(tok.clone())
}

/// Shared cryptographic OIDC JWT verifier (signature via JWKS + `iss` + `aud` + `exp` + `nbf` +
/// `email_verified` + fail-closed allowlist). Returns the verified `VerifiedOidcIdentity`.
pub(crate) async fn verify_oidc_bearer_identity(
    token: &str,
    issuer_url: &str,
    allowed_subs: &[String],
    allowed_emails: &[String],
    extra_audiences: &[String],
) -> Result<VerifiedOidcIdentity, (StatusCode, String)> {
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

/// Shared cryptographic OIDC JWT verifier returning the verified `sub` claim.
pub(crate) async fn verify_oidc_bearer_token(
    token: &str,
    issuer_url: &str,
    allowed_subs: &[String],
    allowed_emails: &[String],
    extra_audiences: &[String],
) -> Result<String, (StatusCode, String)> {
    verify_oidc_bearer_identity(token, issuer_url, allowed_subs, allowed_emails, extra_audiences)
        .await
        .map(|id| id.sub)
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

    // 3. Loopback origins (COL-R6-L2): allow only the daemon's own Host port or standard
    //    MetroDeck/Vite local dev ports (1420, 5173, 4173, 8420, 8429), blocking arbitrary
    //    unrelated local services (e.g. `http://localhost:3000` or `:9999`) from reaching the daemon.
    if is_loopback_hostname(&origin_host_clean) {
        let origin_port = parsed.port_or_known_default();
        if matches!(origin_port, Some(1420 | 5173 | 4173 | 8420 | 8429)) {
            return true;
        }
        if let Some(req_host) = host_header {
            if let Some((req_host_clean, req_port)) = extract_host_and_port(req_host) {
                if is_loopback_hostname(&req_host_clean) {
                    let expected_port = req_port.or(Some(80));
                    if origin_port == expected_port {
                        return true;
                    }
                }
            }
        }
        return false;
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

fn trust_proxy_enabled() -> bool {
    std::env::var("METRODECK_TRUST_PROXY")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Prevent DNS rebinding against direct loopback connections: reject unknown public `Host` headers.
#[cfg(test)]
fn is_allowed_loopback_host(host_header: &str, bind_addr: &str) -> bool {
    is_allowed_loopback_host_with_proxy(host_header, bind_addr, true)
}

fn is_allowed_loopback_host_with_proxy(
    host_header: &str,
    bind_addr: &str,
    allow_configured_hosts: bool,
) -> bool {
    let host = extract_host_name(host_header);
    if host.is_empty() || is_loopback_hostname(&host) {
        return true;
    }
    let bind_host = extract_host_name(bind_addr);
    if !bind_host.is_empty() && bind_host != "0.0.0.0" && bind_host != "::" && host == bind_host {
        return true;
    }
    if allow_configured_hosts {
        if let Ok(extra) = std::env::var("METRODECK_ALLOWED_HOSTS") {
            if extra
                .split(',')
                .map(str::trim)
                .any(|h| !h.is_empty() && h.eq_ignore_ascii_case(&host))
            {
                return true;
            }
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

fn extract_query_param(req: &Request, name: &str) -> Option<String> {
    let query = req.uri().query()?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name && !v.is_empty() {
                return Some(percent_decode(v));
            }
        }
    }
    None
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
        if let Some(tok) = extract_query_param(req, "token") {
            return Some(tok);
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
    // Public health/info/OAuth callback + self-authenticated endpoints (which perform
    // their own cryptographic verification of scoped broker tokens, signed MCP session
    // tokens, rotating mobile/device refresh tokens, or per-infra `mdk_iat_...` / `mdk_irt_...` leases).
    matches!(
        path,
        "/health"
            | "/healthz"
            | "/api/v1/info"
            | "/infra/v1/info"
            | "/api/v1/account/oauth/callback"
            | "/api/v1/auth/device-session/refresh"
            | "/api/v1/auth/device-session/revoke"
            | "/api/v1/internal/git-credential"
            | "/mcp"
            | "/api/v1/infra-leases/rotate"
            | "/api/v1/infra-leases/whoami"
            | "/api/v1/infra-leases/secrets"
            | "/api/v1/infra-leases/secrets/resolve"
    )
}

// ============================================================================
// Rotating Device-Bound Sessions (`mdk_ds_` access + `mdk_dr_` single-use refresh)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredDeviceSession {
    session_id: String,
    family_id: String,
    client_id: String,
    device_name: String,
    subject: String,
    #[serde(default)]
    email: Option<String>,
    access_hash: String,
    access_expires_at: i64,
    refresh_hash: String,
    refresh_expires_at: i64,
    created_at: i64,
    last_used_at: i64,
    #[serde(default)]
    revoked: bool,
    #[serde(default)]
    used_refresh_hashes: Vec<String>,
}

fn device_sessions_cache() -> &'static Mutex<HashMap<PathBuf, Vec<StoredDeviceSession>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<StoredDeviceSession>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn device_sessions_file_path(state: &AppState) -> PathBuf {
    state.config.credentials_dir.join("device_sessions.json")
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn sha256_b64(raw: &str) -> String {
    let d = digest(&SHA256, raw.as_bytes());
    URL_SAFE_NO_PAD.encode(d.as_ref())
}

fn generate_prefixed_secret(prefix: &str) -> Result<String, String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    rng.fill(&mut bytes)
        .map_err(|_| "CSPRNG unavailable".to_string())?;
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

fn load_device_sessions_locked<'a>(
    cache: &'a mut HashMap<PathBuf, Vec<StoredDeviceSession>>,
    path: &Path,
) -> &'a mut Vec<StoredDeviceSession> {
    cache.entry(path.to_path_buf()).or_insert_with(|| {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<StoredDeviceSession>>(&raw).ok())
            .unwrap_or_default()
    })
}

fn persist_device_sessions(path: &Path, sessions: &[StoredDeviceSession]) {
    let Ok(json_bytes) = serde_json::to_vec_pretty(sessions) else {
        return;
    };
    let _ = crate::net_security::write_secret_file_atomic(path, &json_bytes);
}

fn resolve_effective_oidc_allowlist(state: &AppState) -> (Vec<String>, Vec<String>) {
    let mut allowed_subs = state.config.oidc_allowed_subs.clone();
    let mut allowed_emails = state.config.oidc_allowed_emails.clone();
    if allowed_subs.is_empty() && allowed_emails.is_empty() {
        let local_cfg = crate::infra_registry::get_local_infra_config(state);
        if let Some(oidc) = local_cfg.oidc {
            for s in oidc.allowed_subjects {
                let t = s.trim();
                if !t.is_empty() && !allowed_subs.iter().any(|x| x == t) {
                    allowed_subs.push(t.to_string());
                }
            }
            for em in oidc.allowed_emails {
                let t = em.trim();
                if !t.is_empty() && !allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(t)) {
                    allowed_emails.push(t.to_string());
                }
            }
        }
        let prof = crate::account_sync::get_or_init_profile(state);
        for acct in prof.linked_accounts {
            if !acct.subject.trim().is_empty() && !allowed_subs.iter().any(|x| x == &acct.subject) {
                allowed_subs.push(acct.subject);
            }
            if let Some(em) = acct.email.filter(|s| !s.trim().is_empty()) {
                if !allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(&em)) {
                    allowed_emails.push(em);
                }
            }
        }
        if let Some(em) = prof.primary_email.filter(|s| !s.trim().is_empty()) {
            if !allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(&em)) {
                allowed_emails.push(em);
            }
        }
    }
    (allowed_subs, allowed_emails)
}

fn identity_is_still_allowed(
    state: &AppState,
    sub: &str,
    email: Option<&str>,
) -> bool {
    let local_oidc_active = state.config.auth_mode == InfraAuthMode::Disabled && {
        let local_cfg = crate::infra_registry::get_local_infra_config(state);
        local_cfg.enabled && local_cfg.auth_mode == InfraAuthMode::Oidc
    };
    if state.config.auth_mode != InfraAuthMode::Oidc && !local_oidc_active {
        return true;
    }
    let (allowed_subs, allowed_emails) = resolve_effective_oidc_allowlist(state);
    if allowed_subs.is_empty() && allowed_emails.is_empty() {
        return false;
    }
    let sub_ok = !sub.trim().is_empty() && allowed_subs.iter().any(|s| s == sub);
    let email_ok = email
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .is_some_and(|em| allowed_emails.iter().any(|a| a.eq_ignore_ascii_case(em)));
    sub_ok || email_ok
}

fn verify_device_access_token(
    state: &AppState,
    token: &str,
) -> Result<VerifiedOidcIdentity, (StatusCode, String)> {
    let token_hash = sha256_b64(token);
    let path = device_sessions_file_path(state);
    let now = now_unix_secs();

    let mut guard = device_sessions_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = load_device_sessions_locked(&mut guard, &path);
    let Some(sess) = list
        .iter_mut()
        .find(|s| constant_time_eq(s.access_hash.as_bytes(), token_hash.as_bytes()))
    else {
        return Err((StatusCode::UNAUTHORIZED, "unknown device session token".into()));
    };
    if sess.revoked {
        return Err((StatusCode::UNAUTHORIZED, "device session has been revoked".into()));
    }
    if now > sess.access_expires_at || now > sess.created_at + DEVICE_SESSION_MAX_AGE_SECS {
        return Err((StatusCode::UNAUTHORIZED, "device session access token expired".into()));
    }
    let sub = sess.subject.clone();
    let email = sess.email.clone();
    let session_id = sess.session_id.clone();
    let effective_expires_at = sess
        .access_expires_at
        .min(sess.created_at + DEVICE_SESSION_MAX_AGE_SECS);
    sess.last_used_at = now;
    drop(guard);

    if !identity_is_still_allowed(state, &sub, email.as_deref()) {
        return Err((
            StatusCode::FORBIDDEN,
            "device session account is no longer authorized for this daemon".into(),
        ));
    }

    Ok(VerifiedOidcIdentity {
        sub,
        email,
        from_device_session: true,
        expires_at: Some(effective_expires_at),
        device_session_id: Some(session_id),
    })
}

/// SHA-256 base64url hash of the daemon's currently configured pairing token (if any),
/// used to detect pairing-token rotation for long-lived WebSocket connections.
pub(crate) fn current_pairing_token_hash(state: &AppState) -> Option<String> {
    let expected = state
        .config
        .pairing_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let local_pairing = state.config.auth_mode == InfraAuthMode::Disabled && {
                let local_cfg = crate::infra_registry::get_local_infra_config(state);
                local_cfg.enabled && local_cfg.auth_mode == InfraAuthMode::PairingToken
            };
            if state.config.auth_mode == InfraAuthMode::PairingToken || local_pairing {
                crate::infra_registry::load_local_infra_pairing_token(state)
                    .or_else(|| crate::infra_registry::load_infra_token(state, "local-pc"))
            } else {
                None
            }
        })?;
    Some(sha256_b64(&expected))
}

/// Re-validate that a long-lived WebSocket connection's authenticated identity or pairing
/// credential is still unexpired, unrevoked, and authorized (COL-R6-H4).
pub(crate) fn is_ws_identity_active(
    state: &AppState,
    identity: Option<&VerifiedOidcIdentity>,
    pairing_hash: Option<&str>,
) -> bool {
    let now = chrono::Utc::now().timestamp();
    if let Some(id) = identity {
        if let Some(exp) = id.expires_at {
            if now >= exp {
                return false;
            }
        }
        if let Some(ref dsid) = id.device_session_id {
            let path = device_sessions_file_path(state);
            let mut guard = device_sessions_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let list = load_device_sessions_locked(&mut guard, &path);
            let active = list.iter().any(|s| {
                s.session_id == *dsid
                    && !s.revoked
                    && now <= s.access_expires_at
                    && now <= s.created_at + DEVICE_SESSION_MAX_AGE_SECS
            });
            if !active {
                return false;
            }
        }
        if !identity_is_still_allowed(state, &id.sub, id.email.as_deref()) {
            return false;
        }
    }
    if let Some(h) = pairing_hash {
        let Some(current) = current_pairing_token_hash(state) else {
            return false;
        };
        if !constant_time_eq(current.as_bytes(), h.as_bytes()) {
            return false;
        }
    }
    true
}

#[derive(Debug, Deserialize)]
pub struct CreateDeviceSessionBody {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
}

/// `POST /api/v1/auth/device-session` — Exchange a verified OIDC sign-in (or active operator auth)
/// for a 24h access token + 30-day single-use rotating refresh token bound to this device.
pub async fn api_create_device_session(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let identity = req.extensions().get::<VerifiedOidcIdentity>().cloned();
    if state.config.auth_mode == InfraAuthMode::Oidc && identity.is_none() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "valid OIDC identity required to mint a device session" })),
        ));
    }
    let body_bytes = axum::body::to_bytes(req.into_body(), 32 * 1024)
        .await
        .unwrap_or_default();
    let body: CreateDeviceSessionBody = serde_json::from_slice(&body_bytes).unwrap_or(CreateDeviceSessionBody {
        client_id: None,
        device_name: None,
    });

    let access_token = generate_prefixed_secret(DEVICE_ACCESS_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let refresh_token = generate_prefixed_secret(DEVICE_REFRESH_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

    let now = now_unix_secs();
    let access_expires_at = now + DEVICE_ACCESS_TTL_SECS;
    let refresh_expires_at = now + DEVICE_REFRESH_TTL_SECS;
    let session_id = format!("ds_{}", uuid::Uuid::now_v7().simple());
    let family_id = format!("df_{}", uuid::Uuid::now_v7().simple());
    let client_id = body
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mobile-client")
        .chars()
        .take(120)
        .collect::<String>();
    let device_name = body
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Mobile Device")
        .chars()
        .take(120)
        .collect::<String>();

    let (subject, email) = match identity {
        Some(id) => (id.sub, id.email),
        None => ("local-operator".to_string(), None),
    };

    let record = StoredDeviceSession {
        session_id: session_id.clone(),
        family_id,
        client_id: client_id.clone(),
        device_name,
        subject,
        email,
        access_hash: sha256_b64(&access_token),
        access_expires_at,
        refresh_hash: sha256_b64(&refresh_token),
        refresh_expires_at,
        created_at: now,
        last_used_at: now,
        revoked: false,
        used_refresh_hashes: Vec::new(),
    };

    let path = device_sessions_file_path(&state);
    {
        let mut guard = device_sessions_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let list = load_device_sessions_locked(&mut guard, &path);
        // Replace previous non-revoked sessions for the exact same client_id so re-enrolling
        // from the same phone doesn't accumulate stale device rows.
        list.retain(|s| s.client_id != client_id || s.revoked);
        // Prune expired / revoked records older than 7 days
        list.retain(|s| {
            (!s.revoked && now <= s.refresh_expires_at)
                || (now - s.last_used_at < 7 * 24 * 3600)
        });
        list.push(record);
        if list.len() > MAX_DEVICE_SESSIONS_PER_DAEMON {
            list.sort_by_key(|s| s.last_used_at);
            let excess = list.len() - MAX_DEVICE_SESSIONS_PER_DAEMON;
            list.drain(0..excess);
        }
        persist_device_sessions(&path, list);
    }

    Ok(Json(json!({
        "ok": true,
        "session_id": session_id,
        "access_token": access_token,
        "refresh_token": refresh_token,
        "expires_in": DEVICE_ACCESS_TTL_SECS,
        "refresh_expires_in": DEVICE_REFRESH_TTL_SECS,
        "expires_at": access_expires_at,
        "refresh_expires_at": refresh_expires_at,
    })))
}

#[derive(Debug, Deserialize)]
pub struct RefreshDeviceSessionBody {
    pub refresh_token: String,
    #[serde(default)]
    pub client_id: Option<String>,
}

/// `POST /api/v1/auth/device-session/refresh` — Rotate a single-use `mdk_dr_...` refresh token
/// for a new 24h access token + 30d refresh token (with reuse-detection family revocation).
pub async fn api_refresh_device_session(
    State(state): State<AppState>,
    Json(body): Json<RefreshDeviceSessionBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let raw = body.refresh_token.trim();
    if !raw.starts_with(DEVICE_REFRESH_PREFIX) || raw.len() < DEVICE_REFRESH_PREFIX.len() + 16 {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid refresh token format" })),
        ));
    }

    let presented_hash = sha256_b64(raw);
    let path = device_sessions_file_path(&state);
    let now = now_unix_secs();

    let next_access = generate_prefixed_secret(DEVICE_ACCESS_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let next_refresh = generate_prefixed_secret(DEVICE_REFRESH_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

    // Phase 1: validate token state under the device-sessions mutex and release BEFORE SQLite I/O.
    let (sub, email, matched_session_id) = {
        let mut guard = device_sessions_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let list = load_device_sessions_locked(&mut guard, &path);

        // 1. Reuse detection: if this refresh token was already rotated out, revoke the entire family!
        if let Some(reused_family) = list
            .iter()
            .find(|s| {
                s.used_refresh_hashes
                    .iter()
                    .any(|h| constant_time_eq(h.as_bytes(), presented_hash.as_bytes()))
            })
            .map(|s| s.family_id.clone())
        {
            let mut kicked_sessions = Vec::new();
            for s in list.iter_mut() {
                if s.family_id == reused_family {
                    s.revoked = true;
                    kicked_sessions.push(s.session_id.clone());
                }
            }
            persist_device_sessions(&path, list);
            drop(guard);
            for sid in kicked_sessions {
                state.collab.kick_device_session(&sid);
            }
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "refresh token reuse detected — device session revoked" })),
            ));
        }

        let Some(idx) = list
            .iter()
            .position(|s| constant_time_eq(s.refresh_hash.as_bytes(), presented_hash.as_bytes()))
        else {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "invalid or expired device refresh token" })),
            ));
        };

        let sess = &list[idx];
        if sess.revoked {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "device session has been revoked" })),
            ));
        }
        if now > sess.refresh_expires_at || now > sess.created_at + DEVICE_SESSION_MAX_AGE_SECS {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "device refresh token has expired — please sign in again" })),
            ));
        }
        if let Some(cid) = body.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if sess.client_id != cid {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "ok": false, "error": "device session client_id mismatch" })),
                ));
            }
        }
        (
            sess.subject.clone(),
            sess.email.clone(),
            sess.session_id.clone(),
        )
    };

    // Phase 2: perform SQLite allow-list verification OUTSIDE `device_sessions_cache()` mutex.
    let still_allowed = identity_is_still_allowed(&state, &sub, email.as_deref());

    // Phase 3: re-acquire mutex to commit revocation or atomic refresh-token rotation.
    let mut guard = device_sessions_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = load_device_sessions_locked(&mut guard, &path);

    if !still_allowed {
        if let Some(s) = list
            .iter_mut()
            .find(|s| s.session_id == matched_session_id)
        {
            s.revoked = true;
            persist_device_sessions(&path, list);
        }
        drop(guard);
        state.collab.kick_device_session(&matched_session_id);
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "account is no longer authorized for this daemon" })),
        ));
    }

    // Re-check reuse detection in case a concurrent refresh rotated this token during Phase 2.
    if let Some(reused_family) = list
        .iter()
        .find(|s| {
            s.used_refresh_hashes
                .iter()
                .any(|h| constant_time_eq(h.as_bytes(), presented_hash.as_bytes()))
        })
        .map(|s| s.family_id.clone())
    {
        let mut kicked_sessions = Vec::new();
        for s in list.iter_mut() {
            if s.family_id == reused_family {
                s.revoked = true;
                kicked_sessions.push(s.session_id.clone());
            }
        }
        persist_device_sessions(&path, list);
        drop(guard);
        for sid in kicked_sessions {
            state.collab.kick_device_session(&sid);
        }
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "refresh token reuse detected — device session revoked" })),
        ));
    }

    let Some(idx) = list
        .iter()
        .position(|s| constant_time_eq(s.refresh_hash.as_bytes(), presented_hash.as_bytes()))
    else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid or expired device refresh token" })),
        ));
    };
    if list[idx].revoked {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "device session has been revoked" })),
        ));
    }
    if now > list[idx].refresh_expires_at || now > list[idx].created_at + DEVICE_SESSION_MAX_AGE_SECS
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "device refresh token has expired — please sign in again" })),
        ));
    }

    let access_expires_at = (now + DEVICE_ACCESS_TTL_SECS).min(list[idx].created_at + DEVICE_SESSION_MAX_AGE_SECS);
    let refresh_expires_at = (now + DEVICE_REFRESH_TTL_SECS).min(list[idx].created_at + DEVICE_SESSION_MAX_AGE_SECS);

    let old_refresh_hash = list[idx].refresh_hash.clone();
    list[idx].used_refresh_hashes.push(old_refresh_hash);
    if list[idx].used_refresh_hashes.len() > 24 {
        let excess = list[idx].used_refresh_hashes.len() - 24;
        list[idx].used_refresh_hashes.drain(0..excess);
    }
    list[idx].access_hash = sha256_b64(&next_access);
    list[idx].access_expires_at = access_expires_at;
    list[idx].refresh_hash = sha256_b64(&next_refresh);
    list[idx].refresh_expires_at = refresh_expires_at;
    list[idx].last_used_at = now;
    let session_id = list[idx].session_id.clone();

    persist_device_sessions(&path, list);
    drop(guard);

    Ok(Json(json!({
        "ok": true,
        "session_id": session_id,
        "access_token": next_access,
        "refresh_token": next_refresh,
        "expires_in": (access_expires_at - now).max(0),
        "refresh_expires_in": (refresh_expires_at - now).max(0),
        "expires_at": access_expires_at,
        "refresh_expires_at": refresh_expires_at,
    })))
}

#[derive(Debug, Deserialize)]
pub struct RevokeDeviceSessionBody {
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
}

/// `POST /api/v1/auth/device-session/revoke` — Immediately revoke a device session on sign-out.
pub async fn api_revoke_device_session(
    State(state): State<AppState>,
    Json(body): Json<RevokeDeviceSessionBody>,
) -> Json<Value> {
    let ref_hash = body
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with(DEVICE_REFRESH_PREFIX))
        .map(sha256_b64);
    let acc_hash = body
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with(DEVICE_ACCESS_PREFIX))
        .map(sha256_b64);

    if ref_hash.is_none() && acc_hash.is_none() {
        return Json(json!({ "ok": true, "revoked": 0 }));
    }

    let path = device_sessions_file_path(&state);
    let mut guard = device_sessions_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = load_device_sessions_locked(&mut guard, &path);

    let mut target_families: Vec<String> = Vec::new();
    for s in list.iter() {
        let match_ref = ref_hash.as_deref().is_some_and(|h| {
            constant_time_eq(s.refresh_hash.as_bytes(), h.as_bytes())
                || s.used_refresh_hashes
                    .iter()
                    .any(|u| constant_time_eq(u.as_bytes(), h.as_bytes()))
        });
        let match_acc = acc_hash
            .as_deref()
            .is_some_and(|h| constant_time_eq(s.access_hash.as_bytes(), h.as_bytes()));
        if match_ref || match_acc {
            target_families.push(s.family_id.clone());
        }
    }

    let mut revoked = 0usize;
    let mut kicked_session_ids: Vec<String> = Vec::new();
    for s in list.iter_mut() {
        if target_families.contains(&s.family_id) {
            kicked_session_ids.push(s.session_id.clone());
            if !s.revoked {
                s.revoked = true;
                revoked += 1;
            }
        }
    }
    if revoked > 0 {
        persist_device_sessions(&path, list);
    }
    drop(guard);

    for session_id in kicked_session_ids {
        state.collab.kick_device_session(&session_id);
    }

    Json(json!({ "ok": true, "revoked": revoked }))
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

/// Security (SRV-R5-C1): Strict default-deny loopback policy when `auth_mode != Disabled`.
/// ALL mutating requests (`POST`, `PUT`, `PATCH`, `DELETE`), ALL WebSocket upgrades, and ALL
/// API/UI routes (including `/api/v1/sync`, `/api/v1/mcps`, `/api/v1/account/link`,
/// `/api/v1/vscode/status`, `/api/v1/terminals`, `/api/v1/agents`, `/api/v1/secrets/*`,
/// `/api/v1/projects/*/fs/*`, `/api/v1/notes/*`, `/api/v1/specflow/*`, `/api/v1/integrations*`,
/// `/api/v1/approvals*`, `/api/v1/compute/*`, `/api/v1/infras*`, `/api/v1/storage/*`,
/// `/api/v1/updater/*`, `/api/v1/system/*`, `/api/v1/branches/*`, `/branch-ui/*`, and
/// `/api/v1/auth/device-session`) REQUIRE verified Bearer/OIDC/device-session authentication
/// even from `127.0.0.1` / `::1`.
///
/// Only minimal read-only loopback health probes are exempt here; genuinely public or
/// self-authenticated endpoints (`/health`, `/healthz`, `/api/v1/info`, `/mcp`,
/// `/api/v1/internal/git-credential`, `/api/v1/account/oauth/callback`, rotating device-session
/// refresh/revoke, and per-infra lease endpoints) are explicitly allowlisted in `is_public_path`.
fn is_loopback_exempt_when_auth_enabled(method: &Method, path: &str, is_ws_upgrade: bool) -> bool {
    if is_ws_upgrade || !matches!(method, &Method::GET | &Method::HEAD) {
        return false;
    }
    matches!(
        path,
        "/health" | "/healthz" | "/api/v1/info" | "/api/v1/desktop/status"
    )
}

fn apply_branch_ui_csp(is_branch_ui: bool, mut resp: Response) -> Response {
    if is_branch_ui {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            axum::http::HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'"),
        );
    }
    resp
}

pub async fn daemon_auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let req_path = req.uri().path().to_string();
    let is_branch_ui = req_path.starts_with("/branch-ui/") || req_path == "/branch-ui";
    let host_header = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());

    // 1. Always enforce DNS-rebinding Host guard on loopback peer sockets BEFORE Origin
    //    matching (so spoofed `Host: attacker` + `Origin: http://attacker` + `X-Real-Ip`
    //    can never pass same-host Origin matching or bypass Host validation).
    let has_forwarded = req.headers().contains_key("x-forwarded-for")
        || req.headers().contains_key("x-forwarded-host")
        || req.headers().contains_key("forwarded")
        || req.headers().contains_key("x-real-ip")
        || req.headers().contains_key("cf-connecting-ip");
    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| *addr);
    let is_loopback_peer = peer_addr.is_some_and(|addr| addr.ip().is_loopback());
    let is_non_loopback_peer = peer_addr.is_some_and(|addr| !addr.ip().is_loopback()) || has_forwarded;
    let trust_proxy = trust_proxy_enabled();
    if is_loopback_peer {
        let enforce_host_guard =
            state.config.auth_mode == InfraAuthMode::Disabled || !has_forwarded || !trust_proxy;
        if enforce_host_guard {
            if let Some(h) = host_header {
                let allow_configured = !has_forwarded || trust_proxy;
                if !is_allowed_loopback_host_with_proxy(
                    h,
                    &state.config.bind_addr,
                    allow_configured,
                ) {
                    return auth_error_response(
                        StatusCode::FORBIDDEN,
                        "invalid Host header for loopback request",
                    );
                }
            }
        }
    }

    // 2. Always enforce Origin allowlist (blocks cross-origin browser attacks against localhost
    //    even in Disabled auth mode or on loopback connections).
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

    // 2b. Block cross-site browser mutating requests via Sec-Fetch-Site unless the request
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

    let is_ws_upgrade = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        || req_path.ends_with("/ws")
        || req_path.contains("/ws/");

    let req_client_version = req
        .headers()
        .get(crate::updater::CLIENT_VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let effective_auth_mode = if state.config.auth_mode != InfraAuthMode::Disabled {
        state.config.auth_mode
    } else if !is_non_loopback_peer {
        if let Some(ref cv) = req_client_version {
            crate::updater::observe_authenticated_client_version(&state, cv, None, None);
        }
        return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
    } else {
        // Non-loopback peer connection (e.g. via hot Desktop Local Hosting peer listener):
        // always allow public discovery endpoints & CORS preflight, and fail closed on every
        // other route unless Local Hosting is enabled with OIDC or Pairing Token auth!
        if req.method() == Method::OPTIONS || (!is_ws_upgrade && is_public_path(&req_path)) {
            return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
        }
        let local_cfg = crate::infra_registry::get_local_infra_config(&state);
        if !local_cfg.enabled || local_cfg.auth_mode == InfraAuthMode::Disabled {
            return auth_error_response(
                StatusCode::UNAUTHORIZED,
                "remote peer authentication required (enable OIDC or Pairing Token hosting)",
            );
        }
        local_cfg.auth_mode
    };
    if req.method() == Method::OPTIONS || (!is_ws_upgrade && is_public_path(&req_path)) {
        return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
    }

    // Security (SRV-R5-C1): Strict default-deny loopback policy when `auth_mode != Disabled`.
    // Only minimal read-only loopback health probes bypass Bearer/OIDC/device-session auth.
    let is_direct_loopback = is_loopback_peer && !has_forwarded;
    if is_direct_loopback
        && is_loopback_exempt_when_auth_enabled(req.method(), &req_path, is_ws_upgrade)
    {
        return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
    }

    // Security (COL-R6-M1): Accept short-lived single-use `?ticket=` on `/api/v1/collab/ws`
    // so long-lived bearer/OIDC/device tokens are never exposed in WebSocket query strings.
    // Falls back to existing `Authorization` / `?token=` when `?ticket=` is absent.
    if req_path == "/api/v1/collab/ws" {
        if let Some(ticket) = extract_query_param(&req, "ticket") {
            let Some((maybe_identity, maybe_pairing_hash)) =
                state.collab.consume_ws_ticket(&ticket)
            else {
                return auth_error_response(
                    StatusCode::UNAUTHORIZED,
                    "invalid or expired collab WebSocket ticket",
                );
            };
            if !is_ws_identity_active(
                &state,
                maybe_identity.as_ref(),
                maybe_pairing_hash.as_deref(),
            ) {
                return auth_error_response(
                    StatusCode::UNAUTHORIZED,
                    "collab WebSocket ticket identity is expired or revoked",
                );
            }
            let auth_method = if let Some(ref id) = maybe_identity {
                if id.from_device_session {
                    "device_session"
                } else {
                    "oidc_jwt"
                }
            } else if maybe_pairing_hash.is_some() {
                "pairing_token"
            } else {
                "ws_ticket"
            };
            if let Some(identity) = maybe_identity {
                req.extensions_mut().insert(identity);
            }
            req.extensions_mut()
                .insert(VerifiedOperatorAuth { method: auth_method });
            return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
        }
    }

    let Some(token) = extract_bearer_or_query_token(&req) else {
        return auth_error_response(
            StatusCode::UNAUTHORIZED,
            "missing Authorization: Bearer token (or ?token=)",
        );
    };

    match effective_auth_mode {
        InfraAuthMode::Disabled => apply_branch_ui_csp(is_branch_ui, next.run(req).await),
        InfraAuthMode::PairingToken => {
            let expected = state
                .config
                .pairing_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| crate::infra_registry::load_local_infra_pairing_token(&state))
                .or_else(|| crate::infra_registry::load_infra_token(&state, "local-pc"));
            match expected {
                Some(ref exp) if constant_time_eq(token.as_bytes(), exp.as_bytes()) => {
                    let op_auth = VerifiedOperatorAuth { method: "pairing_token" };
                    if let Some(ref cv) = req_client_version {
                        crate::updater::observe_authenticated_client_version(
                            &state,
                            cv,
                            None,
                            Some(&op_auth),
                        );
                    }
                    req.extensions_mut().insert(op_auth);
                    apply_branch_ui_csp(is_branch_ui, next.run(req).await)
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
                    let op_auth = VerifiedOperatorAuth { method: "pairing_token" };
                    if let Some(ref cv) = req_client_version {
                        crate::updater::observe_authenticated_client_version(
                            &state,
                            cv,
                            None,
                            Some(&op_auth),
                        );
                    }
                    req.extensions_mut().insert(op_auth);
                    return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
                }
            }

            // Accept short-lived device-bound access tokens (`mdk_ds_...`) minted from a prior
            // verified OIDC sign-in (still re-checked live against the OIDC allowlist).
            if token.starts_with(DEVICE_ACCESS_PREFIX) {
                match verify_device_access_token(&state, &token) {
                    Ok(identity) => {
                        let op_auth = VerifiedOperatorAuth { method: "device_session" };
                        if let Some(ref cv) = req_client_version {
                            crate::updater::observe_authenticated_client_version(
                                &state,
                                cv,
                                Some(&identity),
                                Some(&op_auth),
                            );
                        }
                        req.extensions_mut().insert(identity);
                        req.extensions_mut().insert(op_auth);
                        return apply_branch_ui_csp(is_branch_ui, next.run(req).await);
                    }
                    Err((status, msg)) => return auth_error_response(status, msg),
                }
            }

            let local_oidc_issuer = crate::infra_registry::get_local_infra_config(&state)
                .oidc
                .map(|o| o.issuer_url.trim().to_string())
                .filter(|s| !s.is_empty());
            let issuer = if state.config.oidc_issuer.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
                daemon_oidc_issuer(&state)
            } else {
                local_oidc_issuer.as_deref().unwrap_or_else(|| daemon_oidc_issuer(&state))
            };

            let (allowed_subs, allowed_emails) = resolve_effective_oidc_allowlist(&state);

            let extra_audiences = daemon_effective_oidc_audiences(&state);

            match verify_oidc_bearer_identity(
                &token,
                issuer,
                &allowed_subs,
                &allowed_emails,
                &extra_audiences,
            )
            .await
            {
                Ok(identity) => {
                    let op_auth = VerifiedOperatorAuth { method: "oidc_jwt" };
                    if let Some(ref cv) = req_client_version {
                        crate::updater::observe_authenticated_client_version(
                            &state,
                            cv,
                            Some(&identity),
                            Some(&op_auth),
                        );
                    }
                    record_verified_oidc_jwt(issuer, &token);
                    req.extensions_mut().insert(identity);
                    req.extensions_mut().insert(op_auth);
                    apply_branch_ui_csp(is_branch_ui, next.run(req).await)
                }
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

        // 3b. SRV-R3-C1: DNS-rebinding with spoofed Origin + X-Real-Ip / X-Forwarded-For MUST still be rejected with 403
        for fwd_hdr in ["x-real-ip", "x-forwarded-for"] {
            let mut rebind_fwd_req = Request::builder()
                .uri("/api/v1/projects")
                .header(header::HOST, "rebind.attacker.example:8420")
                .header(header::ORIGIN, "http://rebind.attacker.example:8420")
                .header(fwd_hdr, "1.2.3.4")
                .body(Body::empty())
                .unwrap();
            rebind_fwd_req
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54325))));
            let resp = app.clone().oneshot(rebind_fwd_req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "spoofed {fwd_hdr} must not bypass loopback DNS-rebinding Host guard"
            );
        }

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

        // When auth_mode != Disabled, unauthenticated remote and proxied requests MUST be rejected
        // on all privileged operator endpoints (even without browser Origin/Sec-Fetch-Mode headers).
        for (method, uri) in [
            (Method::GET, "/api/v1/projects"),
            (Method::GET, "/api/v1/secrets"),
            (Method::POST, "/api/v1/approvals/apr-1/decide"),
            (Method::GET, "/api/v1/extensions"),
            (Method::GET, "/api/v1/infras"),
        ] {
            let mut remote_req = Request::builder()
                .method(method.clone())
                .uri(uri)
                .header(header::HOST, "homelab.ts.net:8420")
                .body(Body::empty())
                .unwrap();
            remote_req
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([100, 70, 189, 55], 55558))));
            let resp = app.clone().oneshot(remote_req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "unauthenticated remote request to {uri} must be rejected in PairingToken mode"
            );

            let mut proxied_req = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::HOST, "127.0.0.1:8420")
                .header("x-forwarded-for", "100.86.10.5")
                .body(Body::empty())
                .unwrap();
            proxied_req
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55558))));
            let resp = app.clone().oneshot(proxied_req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "unauthenticated proxied loopback request to {uri} must be rejected in PairingToken mode"
            );
        }

        // Authenticated loopback request with valid Bearer token succeeds
        let mut authed_cli_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "127.0.0.1:8420")
            .header(header::AUTHORIZATION, "Bearer tok-sec-123")
            .body(Body::empty())
            .unwrap();
        authed_cli_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55559))));
        let resp = app.clone().oneshot(authed_cli_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // SRV-R5-C1: Under strict default-deny loopback policy when auth_mode != Disabled,
        // even direct loopback requests with a Tauri Origin require valid operator credentials,
        // while authenticated Tauri requests succeed (both locally and remotely).
        for tauri_origin in ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"] {
            let mut tauri_local_unauth = Request::builder()
                .uri("/api/v1/projects")
                .header(header::HOST, "127.0.0.1:8420")
                .header(header::ORIGIN, tauri_origin)
                .header("sec-fetch-mode", "cors")
                .body(Body::empty())
                .unwrap();
            tauri_local_unauth
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55559))));
            let resp = app.clone().oneshot(tauri_local_unauth).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "unauthenticated local Tauri origin {tauri_origin} must require auth when auth_mode != Disabled"
            );

            let mut tauri_local_authed = Request::builder()
                .uri("/api/v1/projects")
                .header(header::HOST, "127.0.0.1:8420")
                .header(header::ORIGIN, tauri_origin)
                .header("sec-fetch-mode", "cors")
                .header(header::AUTHORIZATION, "Bearer tok-sec-123")
                .body(Body::empty())
                .unwrap();
            tauri_local_authed
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55559))));
            let resp = app.clone().oneshot(tauri_local_authed).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "authenticated local Tauri origin {tauri_origin} should succeed"
            );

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
            sub: "100000000000000000042".into(),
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
            &["100000000000000000042".into()],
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
                &["100000000000000000042".into()],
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
            oidc_allowed_subs: vec!["100000000000000000042".into()],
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

    #[tokio::test]
    async fn device_session_rotates_detects_reuse_and_enforces_oidc_allowlist() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-devsess-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::Oidc,
            oidc_allowed_subs: vec!["google-sub-42".into()],
            oidc_allowed_emails: vec!["alice@example.com".into()],
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        let app = build_router(state.clone());

        // Mint a device session directly via the handler with a verified OIDC identity extension
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/device-session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "client_id": "phone-1", "device_name": "Pixel 9" }).to_string(),
            ))
            .unwrap();
        req.extensions_mut().insert(VerifiedOidcIdentity {
            sub: "google-sub-42".into(),
            email: Some("alice@example.com".into()),
            from_device_session: false,
            expires_at: None,
            device_session_id: None,
        });
        let created = api_create_device_session(State(state.clone()), req)
            .await
            .unwrap()
            .0;
        let access_1 = created["access_token"].as_str().unwrap().to_string();
        let refresh_1 = created["refresh_token"].as_str().unwrap().to_string();
        assert!(access_1.starts_with(DEVICE_ACCESS_PREFIX));
        assert!(refresh_1.starts_with(DEVICE_REFRESH_PREFIX));

        // Access token authenticates protected endpoints via daemon_auth_middleware
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::AUTHORIZATION, format!("Bearer {access_1}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Rotate refresh token -> yields new pair
        let rot_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/device-session/refresh")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "refresh_token": refresh_1, "client_id": "phone-1" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rot_resp.status(), StatusCode::OK);
        let rot_body = axum::body::to_bytes(rot_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let rot_json: Value = serde_json::from_slice(&rot_body).unwrap();
        let access_2 = rot_json["access_token"].as_str().unwrap().to_string();
        let refresh_2 = rot_json["refresh_token"].as_str().unwrap().to_string();
        assert_ne!(access_1, access_2);
        assert_ne!(refresh_1, refresh_2);

        // New access token works
        let ok_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::AUTHORIZATION, format!("Bearer {access_2}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);

        // Reusing old refresh_1 triggers family revocation -> 401 and invalidates access_2 too!
        let reuse_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/device-session/refresh")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "refresh_token": refresh_1, "client_id": "phone-1" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reuse_resp.status(), StatusCode::UNAUTHORIZED);

        let revoked_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(header::AUTHORIZATION, format!("Bearer {access_2}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(revoked_resp.status(), StatusCode::UNAUTHORIZED);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn high_privilege_loopback_endpoints_and_branch_ui_require_auth_when_enabled() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-auth-r4-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::PairingToken,
            pairing_token: Some("r4-secret-token".into()),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        let app = build_router(state);

        // Even direct 127.0.0.1 requests without Origin MUST fail 401 on all mutating, WS,
        // and sensitive GET endpoints under the strict default-deny loopback policy (SRV-R5-C1).
        for (method, uri) in [
            (Method::POST, "/api/v1/sync"),
            (Method::POST, "/api/v1/mcps"),
            (Method::GET, "/api/v1/mcps"),
            (Method::POST, "/api/v1/account/link"),
            (Method::GET, "/api/v1/account/profile"),
            (Method::POST, "/api/v1/auth/device-session"),
            (Method::POST, "/api/v1/terminals"),
            (Method::GET, "/api/v1/terminals"),
            (Method::POST, "/api/v1/agents"),
            (Method::GET, "/api/v1/agents"),
            (Method::GET, "/api/v1/vscode/status"),
            (Method::GET, "/api/v1/projects/p1/fs/file"),
            (Method::GET, "/api/v1/notes"),
            (Method::GET, "/api/v1/specflow/state"),
            (Method::GET, "/api/v1/integrations"),
            (Method::GET, "/api/v1/approvals"),
            (Method::POST, "/api/v1/approvals/apr-1/decide"),
            (Method::GET, "/api/v1/compute/catalog"),
            (Method::POST, "/api/v1/compute/jobs"),
            (Method::GET, "/api/v1/secrets"),
            (Method::POST, "/api/v1/extensions"),
            (Method::GET, "/api/v1/infras"),
            (Method::POST, "/api/v1/projects/p1/git/push"),
            (Method::POST, "/api/v1/agents/a1/tmux/ensure"),
            (Method::GET, "/api/v1/storage/status"),
            (Method::GET, "/api/v1/system/version"),
            (Method::POST, "/api/v1/system/update/apply"),
            (Method::POST, "/api/v1/system/branches/activate"),
            (Method::GET, "/branch-ui/feat-test/"),
            (Method::GET, "/api/v1/agents/a1/tmux/ws"),
            (Method::GET, "/api/v1/terminals/t1/ws"),
        ] {
            let mut req = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::HOST, "127.0.0.1:8420")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54444))));
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "unauthenticated loopback request to {uri} must be rejected when auth is enabled"
            );
        }

        // WebSocket upgrade header on loopback must also be rejected without auth
        let mut ws_req = Request::builder()
            .method(Method::GET)
            .uri("/health")
            .header(header::HOST, "127.0.0.1:8420")
            .header(header::UPGRADE, "websocket")
            .body(Body::empty())
            .unwrap();
        ws_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54446))));
        let ws_resp = app.clone().oneshot(ws_req).await.unwrap();
        assert_eq!(ws_resp.status(), StatusCode::UNAUTHORIZED);

        // Public health probe on loopback still succeeds without auth
        let mut health_req = Request::builder()
            .method(Method::GET)
            .uri("/health")
            .header(header::HOST, "127.0.0.1:8420")
            .body(Body::empty())
            .unwrap();
        health_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54447))));
        let health_resp = app.clone().oneshot(health_req).await.unwrap();
        assert_eq!(health_resp.status(), StatusCode::OK);

        // With valid Bearer token, /branch-ui/* gets strict CSP header and passes auth
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/branch-ui/nonexistent/")
            .header(header::HOST, "127.0.0.1:8420")
            .header(header::AUTHORIZATION, "Bearer r4-secret-token")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54445))));
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_ne!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("default-src 'self'; frame-ancestors 'none'")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn oidc_outbound_url_validation_blocks_literal_metadata_and_cross_loopback_ips() {
        // Literal cloud metadata IPs MUST be rejected for both issuer_url and jwks_uri (SRV-R5-H3)
        for blocked in [
            "http://169.254.169.254/latest/meta-data",
            "https://169.254.169.254/jwks.json",
            "http://[fd00:ec2::254]/latest/meta-data",
            "https://[fd00:ec2::254]/jwks.json",
            "https://100.100.100.200/jwks.json",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://[::ffff:169.254.169.254]/jwks.json",
        ] {
            assert!(
                validate_oidc_outbound_url("issuer_url", blocked, false).is_err(),
                "issuer_url must reject metadata URL {blocked}"
            );
            assert!(
                validate_oidc_outbound_url("jwks_uri", blocked, false).is_err(),
                "jwks_uri must reject metadata URL {blocked}"
            );
            assert!(
                validate_oidc_outbound_url("jwks_uri", blocked, true).is_err(),
                "jwks_uri must reject metadata URL {blocked} even for loopback issuers"
            );
        }

        // Non-loopback issuer MUST NOT allow loopback jwks_uri (including IPv4-mapped IPv6 loopback, SRV-R6-M2)
        assert!(validate_oidc_outbound_url("jwks_uri", "http://127.0.0.1:8420/jwks", false).is_err());
        assert!(validate_oidc_outbound_url("jwks_uri", "https://127.0.0.1:8420/jwks", false).is_err());
        assert!(validate_oidc_outbound_url("jwks_uri", "https://[::1]:8420/jwks", false).is_err());
        assert!(validate_oidc_outbound_url("jwks_uri", "https://[::ffff:127.0.0.1]:8420/jwks", false).is_err());
        assert!(validate_oidc_outbound_url("jwks_uri", "https://[::ffff:7f00:1]:8420/jwks", false).is_err());
        assert!(validate_oidc_outbound_url("jwks_uri", "https://localhost/jwks", false).is_err());
        assert!(is_loopback_url_host("https://[::ffff:127.0.0.1]:8420/jwks"));
        assert!(NonLoopbackOidcResolver::check_ip("127.0.0.1".parse().unwrap()).is_err());
        assert!(NonLoopbackOidcResolver::check_ip("::1".parse().unwrap()).is_err());
        assert!(NonLoopbackOidcResolver::check_ip("::ffff:127.0.0.1".parse().unwrap()).is_err());
        assert!(NonLoopbackOidcResolver::check_ip("169.254.169.254".parse().unwrap()).is_err());
        assert!(NonLoopbackOidcResolver::check_ip("93.184.216.34".parse().unwrap()).is_ok());

        // Loopback test issuer allows loopback jwks_uri; normal HTTPS issuer allows public HTTPS jwks_uri
        assert!(validate_oidc_outbound_url("jwks_uri", "http://127.0.0.1:9999/jwks", true).is_ok());
        assert!(
            validate_oidc_outbound_url("jwks_uri", "https://www.googleapis.com/oauth2/v3/certs", false)
                .is_ok()
        );
    }

    #[test]
    fn loopback_origin_policy_blocks_unrelated_localhost_ports_and_allows_dev_and_daemon_ports() {
        // Allowed: Tauri shell, Vite dev ports, default daemon port, matching Host port
        assert!(is_allowed_origin("http://127.0.0.1:5173", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("http://localhost:1420", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("http://localhost:4173", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("http://127.0.0.1:8420", Some("127.0.0.1:8420")));
        assert!(is_allowed_origin("http://127.0.0.1:9111", Some("127.0.0.1:9111")));
        assert!(is_allowed_origin("tauri://localhost", Some("127.0.0.1:8420")));

        // Blocked: arbitrary unrelated localhost ports (COL-R6-L2)
        assert!(!is_allowed_origin("http://localhost:3000", Some("127.0.0.1:8420")));
        assert!(!is_allowed_origin("http://127.0.0.1:9999", Some("127.0.0.1:8420")));
        assert!(!is_allowed_origin("http://[::1]:8888", Some("127.0.0.1:8420")));
    }

    #[tokio::test]
    async fn ws_identity_active_enforces_expiry_device_revocation_allowlist_and_pairing_hash() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-ws-active-r6-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::Oidc,
            oidc_allowed_subs: vec!["sub-ok".into()],
            pairing_token: Some("pair-tok-1".into()),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        // Expired identity -> false
        let expired = VerifiedOidcIdentity {
            sub: "sub-ok".into(),
            email: None,
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() - 5),
            device_session_id: None,
        };
        assert!(!is_ws_identity_active(&state, Some(&expired), None));

        // Valid unexpired allowed identity -> true
        let valid = VerifiedOidcIdentity {
            sub: "sub-ok".into(),
            email: None,
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() + 300),
            device_session_id: None,
        };
        assert!(is_ws_identity_active(&state, Some(&valid), None));

        // Disallowed subject -> false
        let disallowed = VerifiedOidcIdentity {
            sub: "sub-revoked".into(),
            email: None,
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() + 300),
            device_session_id: None,
        };
        assert!(!is_ws_identity_active(&state, Some(&disallowed), None));

        // Pairing hash match vs mismatch
        let cur_hash = current_pairing_token_hash(&state).unwrap();
        assert!(is_ws_identity_active(&state, None, Some(&cur_hash)));
        assert!(!is_ws_identity_active(&state, None, Some("stale-hash")));

        // Device session active -> revoked -> false
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/device-session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "client_id": "c1" }).to_string()))
            .unwrap();
        req.extensions_mut().insert(valid.clone());
        let created = api_create_device_session(State(state.clone()), req)
            .await
            .unwrap()
            .0;
        let acc = created["access_token"].as_str().unwrap().to_string();
        let dev_id = verify_device_access_token(&state, &acc).unwrap();
        assert!(dev_id.device_session_id.is_some());
        assert!(dev_id.expires_at.is_some());
        assert!(is_ws_identity_active(&state, Some(&dev_id), None));

        let _ = api_revoke_device_session(
            State(state.clone()),
            Json(RevokeDeviceSessionBody {
                refresh_token: None,
                access_token: Some(acc),
            }),
        )
        .await;
        assert!(
            !is_ws_identity_active(&state, Some(&dev_id), None),
            "revoked device session must immediately fail is_ws_identity_active"
        );

        // Single-use collab WS ticket authenticates `/api/v1/collab/ws` once and fails on replay
        let app = build_router(state.clone());
        let ticket = state.collab.mint_ws_ticket(Some(valid.clone()), None);
        let resp_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/collab/ws?ticket={ticket}"))
                    .header(header::HOST, "127.0.0.1:8420")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // Passes auth middleware (non-WS test request reaches handler instead of 401)
        assert_ne!(
            resp_ok.status(),
            StatusCode::UNAUTHORIZED,
            "valid single-use WS ticket must pass daemon_auth_middleware"
        );
        // Replaying the same single-use ticket must be rejected with 401
        let resp_replay = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/collab/ws?ticket={ticket}"))
                    .header(header::HOST, "127.0.0.1:8420")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_replay.status(), StatusCode::UNAUTHORIZED);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn desktop_non_loopback_peer_requires_local_hosting_auth_and_allows_public_info() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-auth-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            bind_addr: "127.0.0.1:8420".into(),
            db_path: tmp.join("test.db"),
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            auth_mode: InfraAuthMode::Disabled,
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let app = build_router(state.clone());
        let remote_peer: SocketAddr = "100.64.0.22:54321".parse().unwrap();

        // 1. Public discovery `/infra/v1/info` succeeds for non-loopback peer probes
        let mut info_req = Request::builder()
            .uri("/infra/v1/info")
            .header(header::HOST, "100.64.0.11:8420")
            .body(Body::empty())
            .unwrap();
        info_req.extensions_mut().insert(ConnectInfo(remote_peer));
        let info_resp = app.clone().oneshot(info_req).await.unwrap();
        assert_eq!(info_resp.status(), StatusCode::OK);

        // 2. Protected route fails closed (401) from non-loopback peer when Local Hosting is off
        let mut unauth_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "100.64.0.11:8420")
            .body(Body::empty())
            .unwrap();
        unauth_req.extensions_mut().insert(ConnectInfo(remote_peer));
        let unauth_resp = app.clone().oneshot(unauth_req).await.unwrap();
        assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

        // 3. Enable Local Hosting with PairingToken: invalid token -> 401, valid token -> 200
        let mut local_cfg = crate::infra_registry::get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = InfraAuthMode::PairingToken;
        state
            .store
            .set_system_setting("local_host_infra_config", &local_cfg)
            .unwrap();
        let tok_path = crate::infra_registry::local_infra_token_path(&state);
        std::fs::create_dir_all(tok_path.parent().unwrap()).unwrap();
        std::fs::write(&tok_path, "secret-peer-token-123").unwrap();

        let mut bad_tok_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "100.64.0.11:8420")
            .header(header::AUTHORIZATION, "Bearer wrong-token")
            .body(Body::empty())
            .unwrap();
        bad_tok_req.extensions_mut().insert(ConnectInfo(remote_peer));
        let bad_resp = app.clone().oneshot(bad_tok_req).await.unwrap();
        assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

        let mut ok_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "100.64.0.11:8420")
            .header(header::AUTHORIZATION, "Bearer secret-peer-token-123")
            .body(Body::empty())
            .unwrap();
        ok_req.extensions_mut().insert(ConnectInfo(remote_peer));
        let ok_resp = app.clone().oneshot(ok_req).await.unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);

        // 4. Loopback request still works seamlessly for local desktop UI
        let mut local_req = Request::builder()
            .uri("/api/v1/projects")
            .header(header::HOST, "127.0.0.1:8420")
            .body(Body::empty())
            .unwrap();
        local_req
            .extensions_mut()
            .insert(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()));
        let local_resp = app.oneshot(local_req).await.unwrap();
        assert_eq!(local_resp.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn jwks_fetch_serves_stale_cached_keys_on_upstream_outage_within_24h_grace() {
        // Bind and immediately drop a loopback listener so the port refuses connections fast.
        let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        drop(dead_listener);
        let issuer = format!("http://127.0.0.1:{dead_port}");

        let verifier = DaemonOidcVerifier {
            http_loopback: crate::net_security::build_lan_http_client(Duration::from_secs(2), false)
                .ok(),
            http_non_loopback: build_non_loopback_oidc_http_client(Duration::from_secs(2)).ok(),
            jwks_cache: RwLock::new(HashMap::new()),
            last_force_refresh: RwLock::new(HashMap::new()),
            fetch_gate: tokio::sync::Mutex::new(()),
        };

        let cached_key = JwkKey {
            kid: Some("kid-cached-1".into()),
            kty: "OKP".into(),
            alg: Some("EdDSA".into()),
            n: None,
            e: None,
            crv: Some("Ed25519".into()),
            x: Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into()),
            y: None,
            pub_key: None,
        };

        // 1. Seed a stale cache entry (older than 1h JWKS_CACHE_TTL, younger than 24h grace).
        if let Some(two_hours_ago) = Instant::now().checked_sub(Duration::from_secs(2 * 3600)) {
            verifier.jwks_cache.write().await.insert(
                issuer.clone(),
                CachedJwks {
                    fetched_at: two_hours_ago,
                    keys: vec![cached_key.clone()],
                    next_retry_at: None,
                },
            );
            let served = verifier
                .fetch_jwks(&issuer, false)
                .await
                .expect("stale JWKS within 24h grace must be served when upstream is unreachable");
            assert_eq!(served.len(), 1);
            assert_eq!(served[0].kid.as_deref(), Some("kid-cached-1"));

            // Verify error backoff was recorded and subsequent reads bypass `fetch_gate` (<1ms).
            {
                let cache = verifier.jwks_cache.read().await;
                let entry = cache.get(&issuer).expect("cached entry must remain");
                assert!(
                    entry.next_retry_at.is_some_and(|t| t > Instant::now()),
                    "upstream error must set future next_retry_at backoff"
                );
            }
            let _held_gate = verifier.fetch_gate.lock().await;
            let fast_served = tokio::time::timeout(
                Duration::from_millis(100),
                verifier.fetch_jwks(&issuer, false),
            )
            .await
            .expect("backoff-protected JWKS read must not block on fetch_gate")
            .expect("stale JWKS within backoff window must succeed immediately");
            assert_eq!(fast_served[0].kid.as_deref(), Some("kid-cached-1"));
            drop(_held_gate);
        }

        // 2. When no cached entry exists (or cache expired past 24h), upstream failure must fail closed.
        verifier.jwks_cache.write().await.remove(&issuer);
        assert!(
            verifier.fetch_jwks(&issuer, false).await.is_err(),
            "missing JWKS cache must fail closed on upstream error"
        );
        if let Some(too_old) =
            Instant::now().checked_sub(JWKS_STALE_ON_ERROR_MAX + Duration::from_secs(60))
        {
            verifier.jwks_cache.write().await.insert(
                issuer.clone(),
                CachedJwks {
                    fetched_at: too_old,
                    keys: vec![cached_key],
                    next_retry_at: Some(Instant::now() + JWKS_ERROR_BACKOFF),
                },
            );
            assert!(
                verifier.fetch_jwks(&issuer, false).await.is_err(),
                "JWKS older than 24h grace must fail closed on upstream error even if next_retry_at is set"
            );
        }
    }

    #[tokio::test]
    async fn api_refresh_device_session_rotates_and_revokes_disallowed_identity() {
        let dir = std::env::temp_dir().join(format!(
            "ae-auth-refresh-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::state::AppConfig {
            db_path: dir.join("ae.db"),
            credentials_dir: dir.join("creds"),
            workspaces_dir: dir.join("workspaces"),
            auth_mode: InfraAuthMode::Oidc,
            oidc_allowed_subs: vec!["sub-ok".into()],
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        let allowed = VerifiedOidcIdentity {
            sub: "sub-ok".into(),
            email: Some("ok@example.com".into()),
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() + 300),
            device_session_id: None,
        };
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/device-session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "client_id": "c-refresh" }).to_string()))
            .unwrap();
        req.extensions_mut().insert(allowed);
        let created = api_create_device_session(State(state.clone()), req)
            .await
            .unwrap()
            .0;
        let refresh_1 = created["refresh_token"].as_str().unwrap().to_string();

        // 1. Valid refresh rotates token cleanly.
        let rotated = api_refresh_device_session(
            State(state.clone()),
            Json(RefreshDeviceSessionBody {
                refresh_token: refresh_1.clone(),
                client_id: Some("c-refresh".into()),
            }),
        )
        .await
        .expect("allowed identity must rotate cleanly")
        .0;
        let refresh_2 = rotated["refresh_token"].as_str().unwrap().to_string();
        assert_ne!(refresh_1, refresh_2);

        // 2. Disallowed subject is revoked and rejected with 403.
        let disallowed = VerifiedOidcIdentity {
            sub: "sub-removed".into(),
            email: Some("removed@example.com".into()),
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() + 300),
            device_session_id: None,
        };
        let mut req2 = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/device-session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "client_id": "c-disallowed" }).to_string()))
            .unwrap();
        req2.extensions_mut().insert(disallowed);
        let created2 = api_create_device_session(State(state.clone()), req2)
            .await
            .unwrap()
            .0;
        let refresh_disallowed = created2["refresh_token"].as_str().unwrap().to_string();

        let (status, _) = api_refresh_device_session(
            State(state.clone()),
            Json(RefreshDeviceSessionBody {
                refresh_token: refresh_disallowed.clone(),
                client_id: Some("c-disallowed".into()),
            }),
        )
        .await
        .expect_err("disallowed identity must be rejected");
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Re-attempting after revocation returns 401 (revoked).
        let (status2, _) = api_refresh_device_session(
            State(state.clone()),
            Json(RefreshDeviceSessionBody {
                refresh_token: refresh_disallowed,
                client_id: Some("c-disallowed".into()),
            }),
        )
        .await
        .expect_err("revoked session must remain revoked");
        assert_eq!(status2, StatusCode::UNAUTHORIZED);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_effective_oidc_audiences_caches_without_sqlite_locks_and_invalidates_on_settings_change() {
        let dir = std::env::temp_dir().join(format!("mdt-oidc-aud-cache-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::state::AppConfig {
            db_path: dir.join("ae.db"),
            credentials_dir: dir.join("creds"),
            workspaces_dir: dir.join("workspaces"),
            auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: Some("https://idp.example.com".into()),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        // Initially no audiences configured for custom issuer
        assert!(!daemon_oidc_audience_configured(&state));

        // Update local_infra OIDC config -> system_settings_version bumps -> cache invalidates immediately
        let mut local_cfg = crate::infra_registry::get_local_infra_config(&state);
        local_cfg.oidc = Some(metrodeck_protocol::InfraOidcSettings {
            issuer_url: "https://idp.example.com".into(),
            client_id: "custom-client-123".into(),
            audience: None,
            allowed_emails: vec![],
            allowed_subjects: vec![],
            admin_emails: vec![],
            admin_subjects: vec![],
            admin_groups: vec![],
            trusted_providers: vec![],
            allow_github_oauth: false,
        });
        state
            .store
            .set_system_setting(crate::infra_registry::LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();

        let auds = daemon_effective_oidc_audiences(&state);
        assert!(auds.iter().any(|a| a == "custom-client-123"));
        assert!(daemon_oidc_audience_configured(&state));

        // While the SQLite write lock is held, warm cache hits without touching SQLite at all.
        let state_c = state.clone();
        state
            .store
            .with_connection_lock_for_test(|| {
                assert!(daemon_oidc_audience_configured(&state_c));
                assert!(daemon_effective_oidc_audiences(&state_c)
                    .iter()
                    .any(|a| a == "custom-client-123"));
            })
            .unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }
}
