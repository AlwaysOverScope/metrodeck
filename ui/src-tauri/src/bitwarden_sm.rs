//! Native Zero-Knowledge Bitwarden Secrets Manager (`bws://`) Client for Android & Desktop.
//!
//! Talks directly to Bitwarden's Identity & API endpoints over HTTPS (`reqwest` + `rustls-tls`)
//! with ZERO external CLI binaries and ZERO WebView CORS restrictions.
//!
//! Cryptographic flow matches `bitwarden/sdk-internal`:
//! 1. Parse Machine Account Access Token `0.<client_id>.<client_secret>:<b64_key>`
//! 2. Derive 64-byte symmetric key (`enc_key[0..32] || mac_key[32..64]`):
//!    `prk = HMAC-SHA256(b"bitwarden-accesstoken", secret_16)`
//!    `key = HKDF-SHA256::from_prk(prk).expand(b"sm-access-token", 64)`
//! 3. `POST {identity_url}/connect/token` (`grant_type=client_credentials&scope=api.secrets`)
//! 4. Decrypt `encrypted_payload` (`2.<iv>|<ct>|<mac>`) locally to recover 64-byte org key
//! 5. Fetch secrets from `{api_url}/organizations/{org_id}/secrets/sync` and decrypt locally.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

type HmacSha256 = Hmac<Sha256>;
type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;

const DEFAULT_SERVER_URL: &str = "https://vault.bitwarden.com";
const SECRETS_CACHE_TTL: Duration = Duration::from_secs(45);

fn wipe_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference to a single byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn wipe_string(s: &mut String) {
    // SAFETY: Overwriting bytes with 0x00 keeps the String valid UTF-8.
    unsafe { wipe_bytes(s.as_bytes_mut()) };
    s.clear();
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredBwsConfig {
    server_url: String,
    access_token: String,
}

impl Drop for StoredBwsConfig {
    fn drop(&mut self) {
        wipe_string(&mut self.access_token);
    }
}

#[derive(Serialize, Deserialize)]
struct EncryptedStoredBwsEnvelope {
    v: u8,
    enc: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BwsNativeStatus {
    pub ok: bool,
    pub mode: String,
    pub server_url: String,
    pub bw_installed: bool,
    pub bws_installed: bool,
    pub has_api_key: bool,
    pub has_session: bool,
    pub has_bws_token: bool,
    pub bws_secret_count: Option<usize>,
    pub cli_status: String,
    pub unlocked: bool,
    pub connected: bool,
    pub detail: Option<String>,
    pub native_sdk: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BwsSecretMeta {
    pub id: String,
    pub key: String,
    pub project_id: Option<String>,
    pub ref_by_key: String,
    pub ref_by_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BwsProjectMeta {
    pub id: String,
    pub name: String,
    pub read: bool,
    pub write: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BwsTestResult {
    pub ok: bool,
    pub resolved_bytes: Option<usize>,
    pub message: Option<String>,
    pub error: Option<String>,
}

struct ParsedAccessToken {
    client_id: String,
    client_secret: String,
    key_64: [u8; 64],
}

impl Drop for ParsedAccessToken {
    fn drop(&mut self) {
        wipe_string(&mut self.client_secret);
        wipe_bytes(&mut self.key_64);
    }
}

fn decode_b64_flexible(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed.trim_end_matches('=')))
        .map_err(|e| format!("invalid base64: {e}"))
}

/// Parse `0.<access_token_id>.<client_secret>:<base64_16byte_key>` and derive the 64-byte
/// Bitwarden Aes256CbcHmacKey (`enc_key[0..32] || mac_key[32..64]`).
fn parse_access_token(raw: &str) -> Result<ParsedAccessToken, String> {
    let trimmed = raw.trim();
    let (first_part, enc_key_b64) = trimmed
        .split_once(':')
        .ok_or_else(|| "Invalid Bitwarden Secrets Manager access token (missing ':')".to_string())?;
    let parts: Vec<&str> = first_part.split('.').collect();
    if parts.len() != 3 {
        return Err("Invalid Bitwarden Secrets Manager access token format (expected 0.<id>.<secret>:<key>)".into());
    }
    if parts[0] != "0" {
        return Err(format!("Unsupported Bitwarden access token version '{}'", parts[0]));
    }
    let client_id = parts[1].trim().to_string();
    let client_secret = parts[2].trim().to_string();
    if client_id.is_empty() || client_secret.is_empty() {
        return Err("Invalid Bitwarden access token (empty client_id or client_secret)".into());
    }

    let secret_bytes = decode_b64_flexible(enc_key_b64)?;
    if secret_bytes.len() != 16 {
        return Err(format!(
            "Invalid Bitwarden access token key length (expected 16 bytes, got {})",
            secret_bytes.len()
        ));
    }

    // Matches `bitwarden-crypto::derive_shareable_key(secret, "accesstoken", Some("sm-access-token"))`
    let mut mac = <HmacSha256 as Mac>::new_from_slice(b"bitwarden-accesstoken")
        .map_err(|e| format!("hmac init failed: {e}"))?;
    mac.update(&secret_bytes);
    let prk = mac.finalize().into_bytes();

    let hk = Hkdf::<Sha256>::from_prk(&prk).map_err(|e| format!("hkdf init failed: {e}"))?;
    let mut key_64 = [0u8; 64];
    hk.expand(b"sm-access-token", &mut key_64)
        .map_err(|e| format!("hkdf expand failed: {e}"))?;

    Ok(ParsedAccessToken {
        client_id,
        client_secret,
        key_64,
    })
}

/// Decrypt a Bitwarden `EncString` (`2.<iv_b64>|<ct_b64>|<mac_b64>` or `0.<iv_b64>|<ct_b64>`)
/// using a 64-byte `enc_key[0..32] || mac_key[32..64]` symmetric key.
fn decrypt_enc_string(enc: &str, key_64: &[u8; 64]) -> Result<Vec<u8>, String> {
    let (enc_type, rest) = enc
        .trim()
        .split_once('.')
        .ok_or_else(|| "Invalid Bitwarden EncString (missing type prefix)".to_string())?;
    let parts: Vec<&str> = rest.split('|').collect();

    let enc_key = &key_64[0..32];
    let mac_key = &key_64[32..64];

    match enc_type {
        "2" => {
            if parts.len() != 3 {
                return Err("Invalid EncString type 2 (expected iv|ct|mac)".into());
            }
            let iv = decode_b64_flexible(parts[0])?;
            let ct = decode_b64_flexible(parts[1])?;
            let expected_mac = decode_b64_flexible(parts[2])?;
            if iv.len() != 16 {
                return Err(format!("Invalid IV length {}", iv.len()));
            }
            let mut mac = <HmacSha256 as Mac>::new_from_slice(mac_key)
                .map_err(|e| format!("mac init failed: {e}"))?;
            mac.update(&iv);
            mac.update(&ct);
            mac.verify_slice(&expected_mac)
                .map_err(|_| "Bitwarden MAC verification failed (wrong key or tampered ciphertext)".to_string())?;

            let mut buf = ct;
            let dec = Aes256CbcDec::new_from_slices(enc_key, &iv)
                .map_err(|e| format!("aes init failed: {e}"))?;
            let pt = dec
                .decrypt_padded_mut::<Pkcs7>(&mut buf)
                .map_err(|_| "AES-256-CBC padding decryption failed".to_string())?;
            Ok(pt.to_vec())
        }
        "0" => Err(
            "Unauthenticated Bitwarden EncString type '0' (AesCbc256_B64 without HMAC) is rejected"
                .to_string(),
        ),
        other => Err(format!("Unsupported Bitwarden EncString type '{other}'")),
    }
}

/// Encrypt plaintext into a Bitwarden `EncString` type 2 (`2.<iv_b64>|<ct_b64>|<mac_b64>`)
/// using a 64-byte `enc_key[0..32] || mac_key[32..64]` symmetric key and CSPRNG 16-byte IV.
fn encrypt_enc_string(plaintext: &[u8], key_64: &[u8; 64]) -> Result<String, String> {
    let mut iv = [0u8; 16];
    getrandom::getrandom(&mut iv).map_err(|e| format!("CSPRNG IV generation failed: {e}"))?;

    let enc_key = &key_64[0..32];
    let mac_key = &key_64[32..64];

    let enc = Aes256CbcEnc::new_from_slices(enc_key, &iv)
        .map_err(|e| format!("aes encrypt init failed: {e}"))?;
    let ct = enc.encrypt_padded_vec_mut::<Pkcs7>(plaintext);

    let mut mac = <HmacSha256 as Mac>::new_from_slice(mac_key)
        .map_err(|e| format!("mac init failed: {e}"))?;
    mac.update(&iv);
    mac.update(&ct);
    let mac_bytes = mac.finalize().into_bytes();

    Ok(format!(
        "2.{}|{}|{}",
        STANDARD.encode(iv),
        STANDARD.encode(&ct),
        STANDARD.encode(mac_bytes)
    ))
}

fn validate_bws_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(DEFAULT_SERVER_URL.to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Bitwarden server_url contains invalid whitespace or control characters".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("Invalid Bitwarden server_url '{trimmed}': {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Bitwarden server_url must not contain embedded credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Bitwarden server_url must not contain query parameters or fragments".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("Bitwarden server_url '{trimmed}' is missing a host"))?;
    match parsed.scheme() {
        "https" => Ok(trimmed.to_string()),
        "http" => {
            let is_local_test = host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "::1"
                || host == "[::1]";
            if is_local_test {
                Ok(trimmed.to_string())
            } else {
                Err(format!(
                    "Bitwarden server_url must use https:// (plaintext http:// is only allowed for localhost/127.0.0.1 testing, got '{trimmed}')"
                ))
            }
        }
        other => Err(format!(
            "Unsupported Bitwarden server_url scheme '{other}' (expected https://)"
        )),
    }
}

fn resolve_bws_configure_inputs(
    existing: Option<&StoredBwsConfig>,
    access_token: Option<String>,
    server_url: Option<String>,
) -> Result<(String, String), String> {
    let candidate_server = server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .or_else(|| existing.map(|c| c.server_url.clone()))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_string());
    let final_server = validate_bws_server_url(&candidate_server)?;

    let server_changed = existing
        .map(|c| {
            !c.server_url
                .trim()
                .trim_end_matches('/')
                .eq_ignore_ascii_case(&final_server)
        })
        .unwrap_or(false);

    let explicit_token = access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let final_token = match explicit_token {
        Some(tok) => tok,
        None if server_changed => {
            return Err(
                "A fresh Machine Account Access Token must be explicitly provided when changing server_url"
                    .to_string(),
            );
        }
        None => existing
            .map(|c| c.access_token.clone())
            .ok_or_else(|| "Machine Account Access Token is required".to_string())?,
    };

    Ok((final_server, final_token))
}

fn resolve_bitwarden_endpoints(server_url: &str) -> (String, String) {
    let clean = server_url.trim().trim_end_matches('/');
    if clean.is_empty()
        || clean.eq_ignore_ascii_case("https://vault.bitwarden.com")
        || clean.eq_ignore_ascii_case("https://bitwarden.com")
    {
        return (
            "https://identity.bitwarden.com".to_string(),
            "https://api.bitwarden.com".to_string(),
        );
    }
    if clean.eq_ignore_ascii_case("https://vault.bitwarden.eu")
        || clean.eq_ignore_ascii_case("https://bitwarden.eu")
    {
        return (
            "https://identity.bitwarden.eu".to_string(),
            "https://api.bitwarden.eu".to_string(),
        );
    }
    (format!("{clean}/identity"), format!("{clean}/api"))
}

fn is_canonical_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn extract_org_id_from_jwt(jwt: &str) -> Result<String, String> {
    let payload_b64 = jwt
        .split('.')
        .nth(1)
        .ok_or_else(|| "Invalid Bitwarden JWT format".to_string())?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| decode_b64_flexible(payload_b64))
        .map_err(|e| format!("Failed to decode JWT payload: {e}"))?;
    let val: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid JWT JSON: {e}"))?;
    let org_id = val
        .get("organization")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "JWT did not contain 'organization' claim".to_string())?;
    if !is_canonical_uuid(org_id) {
        return Err("JWT 'organization' claim is not a valid canonical UUID".to_string());
    }
    Ok(org_id.to_string())
}

struct AuthenticatedBwsSession {
    bearer_token: String,
    organization_id: String,
    org_key_64: [u8; 64],
    api_url: String,
}

impl Drop for AuthenticatedBwsSession {
    fn drop(&mut self) {
        wipe_string(&mut self.bearer_token);
        wipe_bytes(&mut self.org_key_64);
    }
}

fn build_bws_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("metrodeck")
        .build()
        .map_err(|e| e.to_string())
}

async fn authenticate_bws(
    client: &reqwest::Client,
    cfg: &StoredBwsConfig,
) -> Result<AuthenticatedBwsSession, String> {
    let validated_server = validate_bws_server_url(&cfg.server_url)?;
    let parsed = parse_access_token(&cfg.access_token)?;
    let (identity_url, api_url) = resolve_bitwarden_endpoints(&validated_server);

    let resp = client
        .post(format!("{identity_url}/connect/token"))
        .form(&[
            ("grant_type", "client_credentials"),
            ("scope", "api.secrets"),
            ("client_id", parsed.client_id.as_str()),
            ("client_secret", parsed.client_secret.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("Bitwarden identity request failed: {e}"))?;

    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Bitwarden authentication failed (HTTP {st}): {body}"));
    }

    let token_json: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid token JSON from Bitwarden: {e}"))?;

    let bearer_token = token_json
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(String::from)
        .ok_or_else(|| "Bitwarden token response missing access_token".to_string())?;

    let encrypted_payload = token_json
        .get("encrypted_payload")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Bitwarden token response missing encrypted_payload".to_string())?;

    let mut payload_bytes = decrypt_enc_string(encrypted_payload, &parsed.key_64)?;
    let payload_val: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|e| format!("Invalid decrypted Bitwarden payload JSON: {e}"))?;
    wipe_bytes(&mut payload_bytes);

    let org_key_b64 = payload_val
        .get("encryptionKey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Decrypted Bitwarden payload missing encryptionKey".to_string())?;
    let mut org_key_vec = decode_b64_flexible(org_key_b64)?;
    if org_key_vec.len() != 64 {
        wipe_bytes(&mut org_key_vec);
        return Err(format!(
            "Unexpected Bitwarden org encryptionKey length: {} (expected 64)",
            org_key_vec.len()
        ));
    }
    let mut org_key_64 = [0u8; 64];
    org_key_64.copy_from_slice(&org_key_vec);
    wipe_bytes(&mut org_key_vec);

    let organization_id = extract_org_id_from_jwt(&bearer_token)?;

    Ok(AuthenticatedBwsSession {
        bearer_token,
        organization_id,
        org_key_64,
        api_url,
    })
}

#[derive(Clone)]
struct DecryptedBwsSecret {
    id: String,
    key: String,
    value: String,
    project_id: Option<String>,
}

impl Drop for DecryptedBwsSecret {
    fn drop(&mut self) {
        wipe_string(&mut self.value);
    }
}

struct CachedBwsSecrets {
    fetched_at: Instant,
    server_url: String,
    token_sha256: [u8; 32],
    items: Vec<DecryptedBwsSecret>,
}

impl Drop for CachedBwsSecrets {
    fn drop(&mut self) {
        wipe_bytes(&mut self.token_sha256);
    }
}

static SECRETS_CACHE: OnceLock<Mutex<Option<CachedBwsSecrets>>> = OnceLock::new();

fn secrets_cache() -> &'static Mutex<Option<CachedBwsSecrets>> {
    SECRETS_CACHE.get_or_init(|| Mutex::new(None))
}

fn token_fingerprint(access_token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(access_token.trim().as_bytes());
    hasher.finalize().into()
}

fn cache_matches(cached: &CachedBwsSecrets, cfg: &StoredBwsConfig, token_hash: &[u8; 32]) -> bool {
    cached.server_url == cfg.server_url
        && cached.token_sha256 == *token_hash
        && cached.fetched_at.elapsed() < SECRETS_CACHE_TTL
}

fn invalidate_secrets_cache() {
    if let Ok(mut guard) = secrets_cache().lock() {
        *guard = None;
    }
}

async fn fetch_decrypted_secrets(
    cfg: &StoredBwsConfig,
) -> Result<Vec<DecryptedBwsSecret>, String> {
    fetch_decrypted_secrets_inner(cfg, false).await
}

async fn fetch_decrypted_secrets_inner(
    cfg: &StoredBwsConfig,
    bypass_cache: bool,
) -> Result<Vec<DecryptedBwsSecret>, String> {
    let token_hash = token_fingerprint(&cfg.access_token);
    if !bypass_cache {
        if let Ok(guard) = secrets_cache().lock() {
            if let Some(ref cached) = *guard {
                if cache_matches(cached, cfg, &token_hash) {
                    return Ok(cached.items.clone());
                }
            }
        }
    }

    let client = build_bws_http_client()?;

    let sess = authenticate_bws(&client, cfg).await?;
    let sync_url = format!(
        "{}/organizations/{}/secrets/sync",
        sess.api_url, sess.organization_id
    );
    let resp = client
        .get(&sync_url)
        .bearer_auth(&sess.bearer_token)
        .send()
        .await
        .map_err(|e| format!("Bitwarden secrets sync request failed: {e}"))?;

    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Bitwarden secrets sync returned HTTP {st}: {body}"));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid secrets sync JSON: {e}"))?;

    // Handles `{ secrets: { data: [...] } }` or `{ secrets: [...] }` or `{ data: [...] }`
    let arr = body
        .pointer("/secrets/data")
        .and_then(|v| v.as_array())
        .or_else(|| body.pointer("/secrets").and_then(|v| v.as_array()))
        .or_else(|| body.pointer("/data").and_then(|v| v.as_array()))
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let enc_key = item.get("key").and_then(|v| v.as_str()).unwrap_or("");
        let enc_val = item.get("value").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() || enc_key.is_empty() {
            continue;
        }
        let key_bytes = decrypt_enc_string(enc_key, &sess.org_key_64)?;
        let key = String::from_utf8(key_bytes)
            .map_err(|e| format!("Invalid UTF-8 in secret key: {e}"))?;
        let value = if enc_val.is_empty() {
            String::new()
        } else {
            let val_bytes = decrypt_enc_string(enc_val, &sess.org_key_64)?;
            String::from_utf8(val_bytes)
                .map_err(|e| format!("Invalid UTF-8 in secret value: {e}"))?
        };
        let project_id = item
            .pointer("/projects/0/id")
            .and_then(|v| v.as_str())
            .or_else(|| item.get("projectId").and_then(|v| v.as_str()))
            .map(String::from);
        out.push(DecryptedBwsSecret {
            id,
            key,
            value,
            project_id,
        });
    }
    if let Ok(mut guard) = secrets_cache().lock() {
        *guard = Some(CachedBwsSecrets {
            fetched_at: Instant::now(),
            server_url: cfg.server_url.clone(),
            token_sha256: token_hash,
            items: out.clone(),
        });
    }
    Ok(out)
}

fn config_file_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("failed to resolve app_data_dir: {e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir app_data_dir failed: {e}"))?;
    Ok(dir.join("bitwarden_sm_vault.json"))
}

fn device_key_file_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("failed to resolve app_data_dir: {e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir app_data_dir failed: {e}"))?;
    Ok(dir.join(".bws_device_key"))
}

fn random_temp_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut rand_bytes = [0u8; 8];
    if getrandom::getrandom(&mut rand_bytes).is_ok() {
        let mut hex = String::with_capacity(16);
        for b in rand_bytes {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        format!("{}.{hex}.{seq}", std::process::id())
    } else {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{}.{nanos}.{seq}", std::process::id())
    }
}

fn secure_delete_file(path: &std::path::Path) {
    use std::io::Write;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_file() && !meta.file_type().is_symlink() {
        let len = (meta.len() as usize).clamp(64, 1024 * 1024);
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(path) {
            let zeros = vec![0u8; len];
            let _ = f.write_all(&zeros);
            let _ = f.sync_all();
        }
    }
    let _ = std::fs::remove_file(path);
}

fn write_file_0600_atomic(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bws");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", random_temp_suffix()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("create temp file failed: {e}"))?;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        f.write_all(data)
            .map_err(|e| format!("write temp file failed: {e}"))?;
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("create temp file failed: {e}"))?;
        f.write_all(data)
            .map_err(|e| format!("write temp file failed: {e}"))?;
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp_path, path).map_err(|e| {
        secure_delete_file(&tmp_path);
        format!("atomic commit failed: {e}")
    })?;
    Ok(())
}

fn load_or_create_device_key(app: &AppHandle) -> Result<[u8; 64], String> {
    let key_path = device_key_file_path(app)?;
    if let Ok(mut bytes) = std::fs::read(&key_path) {
        if bytes.len() == 64 {
            let mut key = [0u8; 64];
            key.copy_from_slice(&bytes);
            wipe_bytes(&mut bytes);
            return Ok(key);
        }
        wipe_bytes(&mut bytes);
    }
    let mut key = [0u8; 64];
    getrandom::getrandom(&mut key).map_err(|e| format!("CSPRNG device key failed: {e}"))?;
    write_file_0600_atomic(&key_path, &key).map_err(|e| format!("write device key failed: {e}"))?;
    Ok(key)
}

fn load_stored_config(app: &AppHandle) -> Option<StoredBwsConfig> {
    let path = config_file_path(app).ok()?;
    let raw = std::fs::read_to_string(&path).ok()?;
    if let Ok(env) = serde_json::from_str::<EncryptedStoredBwsEnvelope>(&raw) {
        if env.v == 2 && !env.enc.is_empty() {
            let mut key = load_or_create_device_key(app).ok()?;
            let mut pt = decrypt_enc_string(&env.enc, &key).ok()?;
            wipe_bytes(&mut key);
            let cfg_res = serde_json::from_slice::<StoredBwsConfig>(&pt).ok();
            wipe_bytes(&mut pt);
            let cfg = cfg_res?;
            if cfg.access_token.trim().is_empty() {
                return None;
            }
            return Some(cfg);
        }
    }
    // Transparent migration from legacy plaintext JSON to AES-256-CBC+HMAC-SHA256 at rest
    let cfg: StoredBwsConfig = serde_json::from_str(&raw).ok()?;
    if cfg.access_token.trim().is_empty() {
        return None;
    }
    let _ = save_stored_config(app, &cfg);
    Some(cfg)
}

fn save_stored_config(app: &AppHandle, cfg: &StoredBwsConfig) -> Result<(), String> {
    invalidate_secrets_cache();
    let path = config_file_path(app)?;
    let mut key = load_or_create_device_key(app)?;
    let mut raw_pt = serde_json::to_vec(cfg).map_err(|e| e.to_string())?;
    let enc = encrypt_enc_string(&raw_pt, &key)?;
    wipe_bytes(&mut raw_pt);
    wipe_bytes(&mut key);
    let envelope = EncryptedStoredBwsEnvelope { v: 2, enc };
    let serialized = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
    write_file_0600_atomic(&path, serialized.as_bytes())
        .map_err(|e| format!("write bitwarden config failed: {e}"))?;
    Ok(())
}

fn delete_stored_config(app: &AppHandle) {
    invalidate_secrets_cache();
    if let Ok(path) = config_file_path(app) {
        secure_delete_file(&path);
    }
    if let Ok(key_path) = device_key_file_path(app) {
        secure_delete_file(&key_path);
    }
}

fn disconnected_status(server_url: String, detail: Option<String>) -> BwsNativeStatus {
    BwsNativeStatus {
        ok: true,
        mode: "secrets_manager".to_string(),
        server_url,
        bw_installed: false,
        bws_installed: true,
        has_api_key: false,
        has_session: false,
        has_bws_token: false,
        bws_secret_count: None,
        cli_status: "unauthenticated".to_string(),
        unlocked: false,
        connected: false,
        detail,
        native_sdk: true,
    }
}

#[tauri::command]
pub async fn bws_native_status(app: AppHandle) -> Result<BwsNativeStatus, String> {
    let Some(cfg) = load_stored_config(&app) else {
        return Ok(disconnected_status(DEFAULT_SERVER_URL.to_string(), None));
    };
    match fetch_decrypted_secrets(&cfg).await {
        Ok(list) => Ok(BwsNativeStatus {
            ok: true,
            mode: "secrets_manager".to_string(),
            server_url: cfg.server_url.clone(),
            bw_installed: false,
            bws_installed: true,
            has_api_key: false,
            has_session: false,
            has_bws_token: true,
            bws_secret_count: Some(list.len()),
            cli_status: "unlocked".to_string(),
            unlocked: true,
            connected: true,
            detail: None,
            native_sdk: true,
        }),
        Err(err) => Ok(BwsNativeStatus {
            ok: true,
            mode: "secrets_manager".to_string(),
            server_url: cfg.server_url.clone(),
            bw_installed: false,
            bws_installed: true,
            has_api_key: false,
            has_session: false,
            has_bws_token: true,
            bws_secret_count: None,
            cli_status: "locked".to_string(),
            unlocked: false,
            connected: false,
            detail: Some(err),
            native_sdk: true,
        }),
    }
}

#[tauri::command]
pub async fn bws_native_configure(
    app: AppHandle,
    access_token: Option<String>,
    server_url: Option<String>,
) -> Result<BwsNativeStatus, String> {
    let existing = load_stored_config(&app);
    let (final_server, final_token) =
        resolve_bws_configure_inputs(existing.as_ref(), access_token, server_url)?;

    let candidate = StoredBwsConfig {
        server_url: final_server.clone(),
        access_token: final_token,
    };

    // Always invalidate & bypass cache so rotating/replacing an access_token verifies live
    // against the Bitwarden server before persisting.
    invalidate_secrets_cache();
    let list = fetch_decrypted_secrets_inner(&candidate, true).await?;
    save_stored_config(&app, &candidate)?;

    Ok(BwsNativeStatus {
        ok: true,
        mode: "secrets_manager".to_string(),
        server_url: final_server,
        bw_installed: false,
        bws_installed: true,
        has_api_key: false,
        has_session: false,
        has_bws_token: true,
        bws_secret_count: Some(list.len()),
        cli_status: "unlocked".to_string(),
        unlocked: true,
        connected: true,
        detail: None,
        native_sdk: true,
    })
}

#[tauri::command]
pub async fn bws_native_list_secrets(app: AppHandle) -> Result<Vec<BwsSecretMeta>, String> {
    let cfg = load_stored_config(&app)
        .ok_or_else(|| "Bitwarden Secrets Manager is not configured on this device".to_string())?;
    let list = fetch_decrypted_secrets(&cfg).await?;
    Ok(list
        .into_iter()
        .map(|s| BwsSecretMeta {
            ref_by_key: format!("bws://{}", s.key),
            ref_by_id: format!("bws://{}", s.id),
            id: s.id.clone(),
            key: s.key.clone(),
            project_id: s.project_id.clone(),
        })
        .collect())
}

#[tauri::command]
pub async fn bws_native_test_ref(app: AppHandle, secret_ref: String) -> Result<BwsTestResult, String> {
    let cfg = match load_stored_config(&app) {
        Some(c) => c,
        None => {
            return Ok(BwsTestResult {
                ok: false,
                resolved_bytes: None,
                message: None,
                error: Some("Bitwarden Secrets Manager is not configured on this device".into()),
            });
        }
    };
    let key_or_id = secret_ref
        .trim()
        .strip_prefix("bws://")
        .unwrap_or(secret_ref.trim())
        .trim();
    if key_or_id.is_empty() {
        return Ok(BwsTestResult {
            ok: false,
            resolved_bytes: None,
            message: None,
            error: Some("Reference must be bws://<KEY_NAME> or bws://<UUID>".into()),
        });
    }
    match fetch_decrypted_secrets(&cfg).await {
        Ok(list) => {
            if let Some(found) = list
                .into_iter()
                .find(|s| s.id.eq_ignore_ascii_case(key_or_id) || s.key.eq_ignore_ascii_case(key_or_id))
            {
                let len = found.value.len();
                Ok(BwsTestResult {
                    ok: true,
                    resolved_bytes: Some(len),
                    message: Some(format!(
                        "Decrypted locally on device ({len} bytes — value kept private)"
                    )),
                    error: None,
                })
            } else {
                Ok(BwsTestResult {
                    ok: false,
                    resolved_bytes: None,
                    message: None,
                    error: Some(format!("Secret '{key_or_id}' not found in accessible Machine Account secrets")),
                })
            }
        }
        Err(err) => Ok(BwsTestResult {
            ok: false,
            resolved_bytes: None,
            message: None,
            error: Some(err),
        }),
    }
}

/// Rust-internal only: NEVER expose plaintext secret resolution to WebView IPC.
pub(crate) async fn bws_native_resolve_secret(
    app: AppHandle,
    secret_ref: String,
) -> Result<String, String> {
    let cfg = load_stored_config(&app)
        .ok_or_else(|| "Bitwarden Secrets Manager is not configured on this device".to_string())?;
    let key_or_id = secret_ref
        .trim()
        .strip_prefix("bws://")
        .unwrap_or(secret_ref.trim())
        .trim();
    let list = fetch_decrypted_secrets(&cfg).await?;
    list.into_iter()
        .find(|s| s.id.eq_ignore_ascii_case(key_or_id) || s.key.eq_ignore_ascii_case(key_or_id))
        .map(|s| s.value.clone())
        .ok_or_else(|| format!("Secret '{key_or_id}' not found in Bitwarden Secrets Manager"))
}

#[tauri::command]
pub async fn bws_native_list_projects(app: AppHandle) -> Result<Vec<BwsProjectMeta>, String> {
    let cfg = load_stored_config(&app)
        .ok_or_else(|| "Bitwarden Secrets Manager is not configured on this device".to_string())?;
    let client = build_bws_http_client()?;
    let sess = authenticate_bws(&client, &cfg).await?;
    let url = format!(
        "{}/organizations/{}/projects",
        sess.api_url, sess.organization_id
    );
    let resp = client
        .get(&url)
        .bearer_auth(&sess.bearer_token)
        .send()
        .await
        .map_err(|e| format!("Bitwarden projects list failed: {e}"))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Bitwarden projects list returned HTTP {st}: {body}"));
    }
    let val: Value = resp.json().await.map_err(|e| format!("invalid projects JSON: {e}"))?;
    let arr = val
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let enc_name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() || enc_name.is_empty() {
            continue;
        }
        let name = String::from_utf8(decrypt_enc_string(enc_name, &sess.org_key_64)?)
            .unwrap_or_else(|_| id.clone());
        let read = item.get("read").and_then(|v| v.as_bool()).unwrap_or(true);
        let write = item.get("write").and_then(|v| v.as_bool()).unwrap_or(true);
        out.push(BwsProjectMeta { id, name, read, write });
    }
    Ok(out)
}

#[tauri::command]
pub async fn bws_native_create_secret(
    app: AppHandle,
    key: String,
    value: String,
    project_id: Option<String>,
    note: Option<String>,
) -> Result<BwsSecretMeta, String> {
    let key_clean = key.trim().to_string();
    if key_clean.is_empty() {
        return Err("Secret key name is required".into());
    }
    if value.is_empty() {
        return Err("Secret value is required".into());
    }
    let cfg = load_stored_config(&app)
        .ok_or_else(|| "Bitwarden Secrets Manager is not configured on this device".to_string())?;
    let client = build_bws_http_client()?;
    let sess = authenticate_bws(&client, &cfg).await?;

    let enc_key = encrypt_enc_string(key_clean.as_bytes(), &sess.org_key_64)?;
    let enc_val = encrypt_enc_string(value.as_bytes(), &sess.org_key_64)?;
    let enc_note = encrypt_enc_string(note.as_deref().unwrap_or("").as_bytes(), &sess.org_key_64)?;

    let mut body = json!({
        "key": enc_key,
        "value": enc_val,
        "note": enc_note,
    });
    if let Some(pid) = project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body["projectIds"] = json!([pid]);
    }

    let url = format!(
        "{}/organizations/{}/secrets",
        sess.api_url, sess.organization_id
    );
    let resp = client
        .post(&url)
        .bearer_auth(&sess.bearer_token)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Bitwarden create secret failed: {e}"))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let err_txt = resp.text().await.unwrap_or_default();
        if st.as_u16() == 403 || err_txt.to_lowercase().contains("permission") {
            return Err(format!(
                "Permission denied (HTTP {st}): grant Read & Write access to this Machine Account on the Bitwarden project"
            ));
        }
        return Err(format!("Bitwarden create secret returned HTTP {st}: {err_txt}"));
    }
    let created: Value = resp.json().await.map_err(|e| format!("invalid create secret JSON: {e}"))?;
    let id = created
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    invalidate_secrets_cache();
    Ok(BwsSecretMeta {
        ref_by_key: format!("bws://{key_clean}"),
        ref_by_id: format!("bws://{id}"),
        id,
        key: key_clean,
        project_id: project_id.filter(|s| !s.trim().is_empty()),
    })
}

#[tauri::command]
pub async fn bws_native_delete_secret(app: AppHandle, secret_id: String) -> Result<bool, String> {
    let sid = secret_id.trim();
    if sid.is_empty() {
        return Err("secret_id is required".into());
    }
    let cfg = load_stored_config(&app)
        .ok_or_else(|| "Bitwarden Secrets Manager is not configured on this device".to_string())?;
    let client = build_bws_http_client()?;
    let sess = authenticate_bws(&client, &cfg).await?;

    let url = format!("{}/secrets/delete", sess.api_url);
    let resp = client
        .post(&url)
        .bearer_auth(&sess.bearer_token)
        .json(&json!([sid]))
        .send()
        .await
        .map_err(|e| format!("Bitwarden delete secret failed: {e}"))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Bitwarden delete secret returned HTTP {st}: {body}"));
    }
    invalidate_secrets_cache();
    Ok(true)
}

#[tauri::command]
pub async fn bws_native_disconnect(app: AppHandle) -> Result<BwsNativeStatus, String> {
    delete_stored_config(&app);
    Ok(disconnected_status(DEFAULT_SERVER_URL.to_string(), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_official_bitwarden_access_token_and_payload_test_vectors() {
        // Official test vector from bitwarden/sdk-internal `access_token.rs`
        let raw_token = "0.ec2c1d46-6a4b-4751-a310-af9601317f2d.C2IgxjjLF7qSshsbwe8JGcbM075YXw:X8vbvA0bduihIDe/qrzIQQ==";
        let parsed = parse_access_token(raw_token).unwrap();
        assert_eq!(parsed.client_id, "ec2c1d46-6a4b-4751-a310-af9601317f2d");
        assert_eq!(parsed.client_secret, "C2IgxjjLF7qSshsbwe8JGcbM075YXw");
        assert_eq!(
            STANDARD.encode(parsed.key_64),
            "H9/oIRLtL9nGCQOVDjSMoEbJsjWXSOCb3qeyDt6ckzS3FhyboEDWyTP/CQfbIszNmAVg2ExFganG1FVFGXO/Jg=="
        );

        // Official encrypted_payload vector from bitwarden/sdk-sm `fake-server/src/routes.rs`
        let enc_payload = "2.E9fE8+M/VWMfhhim1KlCbQ==|eLsHR484S/tJbIkM6spnG/HP65tj9A6Tba7kAAvUp+rYuQmGLixiOCfMsqt5OvBctDfvvr/AesBu7cZimPLyOEhqEAjn52jF0eaI38XZfeOG2VJl0LOf60Wkfh3ryAMvfvLj3G4ZCNYU8sNgoC2+IQ==|lNApuCQ4Pyakfo/wwuuajWNaEX/2MW8/3rjXB/V7n+k=";
        let decrypted = decrypt_enc_string(enc_payload, &parsed.key_64).unwrap();
        let val: Value = serde_json::from_slice(&decrypted).unwrap();
        let org_key = decode_b64_flexible(val["encryptionKey"].as_str().unwrap()).unwrap();
        assert_eq!(org_key.len(), 64);

        // Official secret key ciphertext from bitwarden/sdk-sm `fake-server/src/routes.rs`
        let mut org_key_64 = [0u8; 64];
        org_key_64.copy_from_slice(&org_key);
        let secret_key_enc = "2.pMS6/icTQABtulw52pq2lg==|XXbxKxDTh+mWiN1HjH2N1w==|Q6PkuT+KX/axrgN9ubD5Ajk2YNwxQkgs3WJM0S0wtG8=";
        let key_pt = String::from_utf8(decrypt_enc_string(secret_key_enc, &org_key_64).unwrap()).unwrap();
        assert!(!key_pt.is_empty());

        // Roundtrip E2EE encryption -> decryption (SSH key / API token / K-V)
        let ssh_sample = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END OPENSSH PRIVATE KEY-----\n";
        let cipher = encrypt_enc_string(ssh_sample.as_bytes(), &org_key_64).unwrap();
        assert!(cipher.starts_with("2."));
        let plain = String::from_utf8(decrypt_enc_string(&cipher, &org_key_64).unwrap()).unwrap();
        assert_eq!(plain, ssh_sample);
    }

    #[test]
    fn rejects_unauthenticated_enc_string_type_zero() {
        let key_64 = [0x42u8; 64];
        let err = decrypt_enc_string("0.AAAAAAAAAAAAAAAAAAAAAA==|AAAAAAAAAAAAAAAAAAAAAA==", &key_64)
            .expect_err("type 0 unauthenticated EncString must be rejected");
        assert!(err.contains("rejected"), "unexpected err: {err}");
    }

    #[test]
    fn validates_server_url_and_prevents_token_reuse_on_server_change() {
        assert_eq!(
            validate_bws_server_url("https://vault.bitwarden.com/").unwrap(),
            "https://vault.bitwarden.com"
        );
        assert_eq!(
            validate_bws_server_url("http://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            validate_bws_server_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert!(validate_bws_server_url("http://evil.example.com").is_err());
        assert!(validate_bws_server_url("http://192.168.1.50:8080").is_err());
        assert!(validate_bws_server_url("file:///etc/passwd").is_err());
        assert!(validate_bws_server_url("https://user:pass@vault.bitwarden.com").is_err());

        let existing = StoredBwsConfig {
            server_url: "https://vault.bitwarden.com".to_string(),
            access_token: "0.id.secret:AAAAAAAAAAAAAAAAAAAAAA==".to_string(),
        };
        // Changing server_url without supplying a fresh access_token must fail closed.
        let err = resolve_bws_configure_inputs(
            Some(&existing),
            None,
            Some("https://attacker.example.com".to_string()),
        )
        .expect_err("reusing stored token across server_url change must fail");
        assert!(err.contains("server_url"));

        // Keeping the same server_url can reuse the stored token.
        let (srv, tok) = resolve_bws_configure_inputs(
            Some(&existing),
            None,
            Some("https://vault.bitwarden.com/".to_string()),
        )
        .expect("same server_url should allow token reuse");
        assert_eq!(srv, "https://vault.bitwarden.com");
        assert_eq!(tok, existing.access_token);

        // Changing server_url with an explicit fresh token succeeds.
        let (srv2, tok2) = resolve_bws_configure_inputs(
            Some(&existing),
            Some("0.new.secret:BBBBBBBBBBBBBBBBBBBBBB==".to_string()),
            Some("https://vault.bitwarden.eu".to_string()),
        )
        .expect("new server_url with explicit token should succeed");
        assert_eq!(srv2, "https://vault.bitwarden.eu");
        assert_eq!(tok2, "0.new.secret:BBBBBBBBBBBBBBBBBBBBBB==");
    }

    #[test]
    fn extract_org_id_requires_canonical_uuid_and_atomic_write_enforces_0600() {
        let make_jwt = |org: &str| {
            let hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#);
            let body = URL_SAFE_NO_PAD.encode(format!(r#"{{"organization":"{org}"}}"#).as_bytes());
            format!("{hdr}.{body}.sig")
        };

        assert_eq!(
            extract_org_id_from_jwt(&make_jwt("ec2c1d46-6a4b-4751-a310-af9601317f2d")).unwrap(),
            "ec2c1d46-6a4b-4751-a310-af9601317f2d"
        );
        for bad in [
            "../other",
            "ec2c1d46-6a4b-4751-a310-af9601317f2d/../../admin",
            "ec2c1d46-6a4b-4751-a310-af9601317f2d?foo=bar",
            "ec2c1d46-6a4b-4751-a310-af9601317f2d#frag",
            "not-a-uuid",
            "",
        ] {
            assert!(
                extract_org_id_from_jwt(&make_jwt(bad)).is_err(),
                "expected rejection for org_id: {bad}"
            );
        }

        let dir = std::env::temp_dir().join(format!("mdt-bws-perm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(".bws_device_key");
        write_file_0600_atomic(&f, &[0xAB; 64]).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), vec![0xAB; 64]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0600 mode, got {mode:o}");
        }
        // Round-3 M-2: unique randomized temp suffixes and secure_delete_file removes key file
        assert_ne!(random_temp_suffix(), random_temp_suffix());
        secure_delete_file(&f);
        assert!(!f.exists(), "secure_delete_file must remove .bws_device_key");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secrets_cache_is_keyed_by_server_url_and_token_sha256() {
        let cfg_a = StoredBwsConfig {
            server_url: "https://vault.bitwarden.com".to_string(),
            access_token: "0.id-a.secret-a:AAAAAAAAAAAAAAAAAAAAAA==".to_string(),
        };
        let cfg_b = StoredBwsConfig {
            server_url: "https://vault.bitwarden.com".to_string(),
            access_token: "0.id-b.secret-b:BBBBBBBBBBBBBBBBBBBBBB==".to_string(),
        };
        let cfg_eu = StoredBwsConfig {
            server_url: "https://vault.bitwarden.eu".to_string(),
            access_token: cfg_a.access_token.clone(),
        };

        let hash_a = token_fingerprint(&cfg_a.access_token);
        let hash_b = token_fingerprint(&cfg_b.access_token);
        assert_ne!(hash_a, hash_b);

        let entry = CachedBwsSecrets {
            fetched_at: Instant::now(),
            server_url: cfg_a.server_url.clone(),
            token_sha256: hash_a,
            items: vec![],
        };

        assert!(cache_matches(&entry, &cfg_a, &hash_a));
        assert!(
            !cache_matches(&entry, &cfg_b, &hash_b),
            "rotated access_token on the same server_url must never hit stale cache"
        );
        assert!(
            !cache_matches(&entry, &cfg_eu, &hash_a),
            "different server_url must never hit cache"
        );
    }
}
