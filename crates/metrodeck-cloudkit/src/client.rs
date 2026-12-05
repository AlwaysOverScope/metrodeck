use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::error::{CloudKitError, CloudKitResult};
use crate::token::TokenStore;
use crate::types::{ChangesPage, RecordOperation, RecordResult};

pub const DEFAULT_BASE_URL: &str = "https://api.apple-cloudkit.com";

/// Response header carrying the rotated web auth token. Apple's reference only says "a new
/// token is provided in the response"; the Phase 0 spike confirmed this header against the
/// live service on 2026-12-05. A top-level JSON `ckWebAuthToken` is still accepted as a fallback.
pub const ROTATED_TOKEN_HEADER: &str = "x-apple-cloudkit-web-auth-token";

/// Retry policy for transient failures (throttling, 5xx, network): attempts and delay cap.
const MAX_ATTEMPTS: u32 = 4;
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    Development,
    Production,
}

impl Environment {
    fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Production => "production",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Database {
    Private,
    Public,
    Shared,
}

impl Database {
    fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
            Self::Shared => "shared",
        }
    }
}

#[derive(Clone)]
pub struct CloudKitConfig {
    /// e.g. `iCloud.dev.metrodeck.app`
    pub container: String,
    pub environment: Environment,
    /// API token from the CloudKit Console (not secret on its own: it only identifies the app).
    pub api_token: String,
    pub base_url: String,
}

impl std::fmt::Debug for CloudKitConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudKitConfig")
            .field("container", &self.container)
            .field("environment", &self.environment)
            .field("api_token", &"<redacted>")
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// reqwest errors print the request URL, which carries ckAPIToken and ckWebAuthToken.
fn net_err(e: reqwest::Error) -> CloudKitError {
    CloudKitError::Network(e.without_url().to_string())
}

impl CloudKitConfig {
    pub fn new(container: &str, environment: Environment, api_token: &str) -> Self {
        Self {
            container: container.to_string(),
            environment,
            api_token: api_token.to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }
}

pub struct CloudKitClient {
    cfg: CloudKitConfig,
    http: reqwest::Client,
    tokens: Arc<dyn TokenStore>,
    /// One request in flight at a time: each web auth token is valid for one round trip.
    gate: Mutex<()>,
    rotations: AtomicU64,
    /// Diagnostics for the spike: header names of the last response and where the last
    /// rotated token was found. Never holds token values.
    last_diag: std::sync::Mutex<(Vec<String>, Option<String>)>,
}

impl CloudKitClient {
    pub fn new(cfg: CloudKitConfig, tokens: Arc<dyn TokenStore>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("metrodeck-cloudkit/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            cfg,
            http,
            tokens,
            gate: Mutex::new(()),
            rotations: AtomicU64::new(0),
            last_diag: std::sync::Mutex::new((Vec::new(), None)),
        }
    }

    pub fn config(&self) -> &CloudKitConfig {
        &self.cfg
    }

    /// How many rotated tokens the server has handed back so far (diagnostics / spike).
    pub fn rotations_seen(&self) -> u64 {
        self.rotations.load(Ordering::Relaxed)
    }

    /// Header names of the last response, and where its rotated token came from
    /// (`header:<name>` or `json:ckWebAuthToken`), if any.
    pub fn last_response_diagnostics(&self) -> (Vec<String>, Option<String>) {
        self.last_diag.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Stores a token delivered by the sign-in callback.
    pub fn set_web_auth_token(&self, token: &str) -> CloudKitResult<()> {
        self.tokens.save(token.trim())
    }

    pub fn sign_out(&self) -> CloudKitResult<()> {
        self.tokens.clear()
    }

    fn url(&self, db: Database, subpath: &str) -> String {
        format!(
            "{}/database/1/{}/{}/{}/{}",
            self.cfg.base_url.trim_end_matches('/'),
            self.cfg.container,
            self.cfg.environment.as_str(),
            db.as_str(),
            subpath.trim_start_matches('/')
        )
    }

    /// Sends one CloudKit request, rotating and persisting the web auth token.
    pub async fn request(&self, method: Method, db: Database, subpath: &str, body: Option<Value>) -> CloudKitResult<Value> {
        let _one_at_a_time = self.gate.lock().await;
        let sent_token = self.tokens.load()?;

        let mut query: Vec<(&str, &str)> = vec![("ckAPIToken", self.cfg.api_token.as_str())];
        if let Some(t) = sent_token.as_deref() {
            query.push(("ckWebAuthToken", t));
        }
        let mut req = self.http.request(method, self.url(db, subpath)).query(&query);
        if let Some(b) = &body {
            req = req.json(b);
        }
        let resp = req.send().await.map_err(net_err)?;

        let status = resp.status();
        let header_names: Vec<String> = resp.headers().keys().map(|k| k.as_str().to_string()).collect();
        let header_token = resp
            .headers()
            .get(ROTATED_TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(|v| (ROTATED_TOKEN_HEADER, v.to_string()));
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let text = resp.text().await.map_err(net_err)?;
        let json: Value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
        };

        // Persist the replacement token first: the one we sent is already dead.
        let rotated = header_token.map(|(h, v)| (format!("header:{h}"), v)).or_else(|| {
            json.get("ckWebAuthToken")
                .and_then(Value::as_str)
                .map(|v| ("json:ckWebAuthToken".to_string(), v.to_string()))
        });
        let mut source = None;
        if let Some((from, new_token)) = rotated.filter(|(_, t)| !t.trim().is_empty()) {
            self.tokens.save(new_token.trim())?;
            self.rotations.fetch_add(1, Ordering::Relaxed);
            source = Some(from);
        }
        *self.last_diag.lock().unwrap_or_else(|e| e.into_inner()) = (header_names, source);

        if status.is_success() {
            return Ok(json);
        }
        Err(self.map_error(status, &json, retry_after, sent_token.is_some()))
    }

    /// [`Self::request`], retried with backoff on throttling, 5xx and network errors.
    /// Honours CloudKit's retry-after. Auth, conflict and quota errors are never retried.
    pub async fn request_retrying(&self, method: Method, db: Database, subpath: &str, body: Option<Value>) -> CloudKitResult<Value> {
        let mut attempt = 1;
        loop {
            match self.request(method.clone(), db, subpath, body.clone()).await {
                Err(e) if e.is_transient() && attempt < MAX_ATTEMPTS => {
                    let backoff = match &e {
                        CloudKitError::Throttled { retry_after: Some(d) } => *d,
                        _ => Duration::from_millis(500 * 2u64.pow(attempt - 1)),
                    }
                    .min(MAX_BACKOFF);
                    tracing::debug!(attempt, ?backoff, error = %e, "CloudKit transient error; retrying");
                    tokio::time::sleep(backoff).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn map_error(&self, status: StatusCode, json: &Value, retry_after: Option<u64>, sent_token: bool) -> CloudKitError {
        let code = json.get("serverErrorCode").and_then(Value::as_str).unwrap_or_default().to_string();
        let reason = json.get("reason").and_then(Value::as_str).unwrap_or_default().to_string();
        match (status.as_u16(), code.as_str()) {
            (421, _) | (_, "AUTHENTICATION_REQUIRED") => {
                if sent_token {
                    // Our session expired or was revoked; never resend it.
                    let _ = self.tokens.clear();
                }
                CloudKitError::AuthRequired {
                    redirect_url: json.get("redirectURL").and_then(Value::as_str).map(str::to_string),
                }
            }
            (401, _) | (_, "AUTHENTICATION_FAILED") => {
                let _ = self.tokens.clear();
                CloudKitError::AuthFailed(reason)
            }
            (429, _) | (503, _) | (_, "THROTTLED") | (_, "TRY_AGAIN_LATER") => CloudKitError::Throttled {
                retry_after: retry_after
                    .or_else(|| json.get("retryAfter").and_then(Value::as_u64))
                    .map(Duration::from_secs),
            },
            (409, _) | (_, "CONFLICT") => CloudKitError::Conflict(reason),
            (413, _) | (_, "QUOTA_EXCEEDED") => CloudKitError::QuotaExceeded,
            (s, _) => CloudKitError::Server { status: s, code, reason },
        }
    }

    // -- Typed operations -------------------------------------------------------------

    /// The signed-in user (`users/current`). The cheapest call to check a session.
    pub async fn current_user(&self) -> CloudKitResult<Value> {
        self.request_retrying(Method::GET, Database::Public, "users/current", None).await
    }

    /// Creates a custom zone in the private database (needed for change tracking).
    pub async fn ensure_zone(&self, zone: &str) -> CloudKitResult<()> {
        let body = json!({ "operations": [{ "operationType": "create", "zone": { "zoneID": { "zoneName": zone } } }] });
        let resp = self.request_retrying(Method::POST, Database::Private, "zones/modify", Some(body)).await?;
        let zones = resp.get("zones").and_then(Value::as_array).cloned().unwrap_or_default();
        match zones.iter().find_map(|z| z.get("serverErrorCode").and_then(Value::as_str)) {
            Some(code) => Err(CloudKitError::Server { status: 200, code: code.to_string(), reason: format!("zone {zone}") }),
            None => Ok(()),
        }
    }

    pub async fn modify_records(&self, zone: &str, ops: &[RecordOperation]) -> CloudKitResult<Vec<RecordResult>> {
        let body = json!({ "operations": ops, "zoneID": { "zoneName": zone }, "atomic": false });
        let resp = self.request_retrying(Method::POST, Database::Private, "records/modify", Some(body)).await?;
        Ok(records_of(&resp))
    }

    pub async fn lookup_records(&self, zone: &str, record_names: &[&str]) -> CloudKitResult<Vec<RecordResult>> {
        let records: Vec<Value> = record_names.iter().map(|n| json!({ "recordName": n })).collect();
        let body = json!({ "records": records, "zoneID": { "zoneName": zone } });
        let resp = self.request_retrying(Method::POST, Database::Private, "records/lookup", Some(body)).await?;
        Ok(records_of(&resp))
    }

    /// Records changed in `zone` since `sync_token` (all records when `None`).
    pub async fn record_changes(&self, zone: &str, sync_token: Option<&str>) -> CloudKitResult<ChangesPage> {
        let mut body = json!({ "zoneID": { "zoneName": zone } });
        if let Some(t) = sync_token {
            body["syncToken"] = json!(t);
        }
        let resp = self.request_retrying(Method::POST, Database::Private, "records/changes", Some(body)).await?;
        Ok(ChangesPage {
            records: records_of(&resp),
            sync_token: resp.get("syncToken").and_then(Value::as_str).map(str::to_string),
            more_coming: resp.get("moreComing").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Uploads `bytes` for an asset field. Returns the value to store in that field via
    /// `modify_records` (CloudKit's two-step asset upload).
    pub async fn upload_asset(&self, zone: &str, record_type: &str, record_name: &str, field_name: &str, bytes: Vec<u8>) -> CloudKitResult<Value> {
        let body = json!({
            "zoneID": { "zoneName": zone },
            "tokens": [{ "recordType": record_type, "recordName": record_name, "fieldName": field_name }],
        });
        let resp = self.request_retrying(Method::POST, Database::Private, "assets/upload", Some(body)).await?;
        let url = resp
            .pointer("/tokens/0/url")
            .and_then(Value::as_str)
            .ok_or_else(|| CloudKitError::InvalidResponse("assets/upload returned no upload URL".into()))?;
        let up = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .map_err(net_err)?;
        let status = up.status();
        let v: Value = up.json().await.map_err(|e| CloudKitError::InvalidResponse(e.without_url().to_string()))?;
        if !status.is_success() {
            return Err(CloudKitError::Server { status: status.as_u16(), code: "ASSET_UPLOAD".into(), reason: v.to_string() });
        }
        v.get("singleFile")
            .cloned()
            .ok_or_else(|| CloudKitError::InvalidResponse("asset upload returned no singleFile".into()))
    }

    /// Downloads an asset field value returned by a lookup or changes call.
    pub async fn download_asset(&self, asset: &Value, file_name: &str) -> CloudKitResult<Vec<u8>> {
        let url = asset
            .get("downloadURL")
            .and_then(Value::as_str)
            .ok_or_else(|| CloudKitError::InvalidResponse("asset has no downloadURL".into()))?
            .replace("${f}", file_name);
        let resp = self.http.get(url).send().await.map_err(net_err)?;
        if !resp.status().is_success() {
            return Err(CloudKitError::Server { status: resp.status().as_u16(), code: "ASSET_DOWNLOAD".into(), reason: String::new() });
        }
        Ok(resp.bytes().await.map_err(net_err)?.to_vec())
    }
}

fn records_of(resp: &Value) -> Vec<RecordResult> {
    resp.get("records")
        .and_then(Value::as_array)
        .map(|rs| rs.iter().map(RecordResult::from_value).collect())
        .unwrap_or_default()
}
