//! Embedded Client-Only Core (`127.0.0.1`) for Android & Mobile Tauri Builds.
//!
//! Runs an in-process, pure-Rust Axum HTTP + resumable SSE control plane inside the mobile app
//! (zero C dependencies, zero `portable-pty`, zero local tmux/CLI spawning). It gives the mobile
//! UI the exact same always-local `127.0.0.1` architecture as Desktop:
//! - Always-available local account state, projects, tasks, infra directory, and durable subway
//!   outbox persisted atomically to Android app-private storage.
//! - Read-only local hosting: explicitly refuses local session spawning (`client_only: true`,
//!   `can_host_local_sessions: false`) and forwards all agent spawns, prompts, transcripts,
//!   approvals, integrations, and usage summaries to the user's remote compute daemons (Homelab,
//!   Desktop PC, MacBook).
//! - Live upstream peer SSE relay + automatic `waiting_for_infra` subway prompt flushing when a
//!   remote compute machine recovers from a tunnel blackout.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::stream::{self, FuturesUnordered, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::BroadcastStream;
use tower_http::cors::{AllowHeaders, AllowOrigin, CorsLayer};
use uuid::Uuid;

const LOOPBACK_TOKEN_HEADER: &str = "x-metrodeck-loopback-token";
const MAX_PEER_SSE_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const MAX_PEER_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_HEALTH_JSON_BYTES: usize = 256 * 1024;
const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
const MAX_IDEMPOTENCY_ACKS: usize = 512;
const MAX_WAITING_PROMPTS: usize = 256;
const MAX_ROUTE_ENTRIES: usize = 2048;
const MAX_SYNC_COMMANDS_PER_BATCH: usize = 256;
const PEER_CACHE_ONLINE_TTL: Duration = Duration::from_secs(10);
const PEER_CACHE_OFFLINE_TTL: Duration = Duration::from_secs(20);
const MAX_CANDIDATE_URLS_PER_PEER: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddedCoreStatus {
    pub supported: bool,
    pub running: bool,
    pub client_only: bool,
    pub can_host_local_sessions: bool,
    pub url: Option<String>,
    pub loopback_token: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CoreEvent {
    seq: i64,
    event_id: String,
    event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    payload: Value,
    created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QueuedRemotePrompt {
    id: String,
    agent_id: String,
    infra_id: String,
    prompt: String,
    source: String,
    queued_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedCoreState {
    latest_seq: i64,
    events: Vec<CoreEvent>,
    projects: Vec<Value>,
    tasks: Vec<Value>,
    managed_infras: Vec<Value>,
    account_profile: Value,
    idempotency_acks: HashMap<String, Value>,
    #[serde(default)]
    idempotency_ack_order: Vec<String>,
    waiting_prompts: Vec<QueuedRemotePrompt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerAuthMode {
    Oidc,
    PairingToken,
    Disabled,
    Auto,
}

#[derive(Clone)]
struct ResolvedPeer {
    infra_id: String,
    infra_name: String,
    base_url: String,
    auth_token: Option<String>,
    auth_mode: PeerAuthMode,
    version: Option<String>,
}

#[derive(Clone)]
struct PeerProbeCacheEntry {
    urls: Vec<String>,
    infra_name: String,
    auth_token: Option<String>,
    auth_mode: PeerAuthMode,
    peer: Option<ResolvedPeer>,
    expires_at: Instant,
}

struct BoundedPeerRoutes {
    entries: HashMap<String, (Instant, ResolvedPeer)>,
    max_entries: usize,
}

impl BoundedPeerRoutes {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
        }
    }

    fn get(&self, key: &str) -> Option<ResolvedPeer> {
        self.entries.get(key).map(|(_, p)| p.clone())
    }

    /// Records or refreshes a route only if unowned or already owned by `peer.infra_id`.
    /// Returns `false` if a different `infra_id` already owns the live route, preventing
    /// cross-peer route table poisoning.
    fn upsert_owned(&mut self, key: &str, peer: ResolvedPeer) -> bool {
        if !is_safe_path_segment(key) {
            return false;
        }
        if let Some((ts, existing)) = self.entries.get_mut(key) {
            if existing.infra_id != peer.infra_id {
                return false;
            }
            *ts = Instant::now();
            *existing = peer;
            return true;
        }
        if self.entries.len() >= self.max_entries {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(key.to_string(), (Instant::now(), peer));
        true
    }

    fn remove_infra(&mut self, infra_id: &str) {
        self.entries.retain(|_, (_, p)| p.infra_id != infra_id);
    }
}

#[derive(Clone)]
struct HardenedPeerHttp {
    http_private: reqwest::Client,
    http_mesh_strict: reqwest::Client,
    https: reqwest::Client,
}

impl HardenedPeerHttp {
    fn build(request_timeout: Option<Duration>) -> Result<Self, String> {
        let make =
            |resolver: crate::private_http::PrivateHttpSafeDnsResolver| -> Result<reqwest::Client, String> {
                let mut builder = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .no_proxy()
                    .connect_timeout(Duration::from_secs(2))
                    .dns_resolver(Arc::new(resolver));
                if let Some(timeout) = request_timeout {
                    builder = builder.timeout(timeout);
                }
                builder
                    .build()
                    .map_err(|e| format!("failed to build hardened peer HTTP client: {e}"))
            };
        Ok(Self {
            http_private: make(crate::private_http::PrivateHttpSafeDnsResolver::new(true))?,
            http_mesh_strict: make(
                crate::private_http::PrivateHttpSafeDnsResolver::new_strict_mesh_or_loopback(),
            )?,
            https: make(crate::private_http::PrivateHttpSafeDnsResolver::new(false))?,
        })
    }

    fn client_for_url(&self, url: &reqwest::Url, require_mesh_strict: bool) -> &reqwest::Client {
        if url.scheme() == "http" {
            if require_mesh_strict {
                &self.http_mesh_strict
            } else {
                &self.http_private
            }
        } else {
            &self.https
        }
    }
}

fn generate_loopback_token() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::getrandom(&mut bytes).is_err() {
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        bytes[..16].copy_from_slice(u1.as_bytes());
        bytes[16..].copy_from_slice(u2.as_bytes());
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_valid_nonzero_port(port_str: &str) -> bool {
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().map(|p| p > 0).unwrap_or(false)
}

/// Validates whether `origin` is permitted for embedded core CORS/requests.
/// In release builds (`allow_dev_loopback == false`), only native WebView origins are allowed;
/// `http://localhost*` and `http://127.0.0.1*` are accepted ONLY in debug builds for Vite dev.
pub(crate) fn is_allowed_embedded_origin_with_dev_loopback(
    origin: &str,
    allow_dev_loopback: bool,
) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "tauri://localhost"
            | "http://tauri.localhost"
            | "https://tauri.localhost"
            | "capacitor://localhost"
    ) {
        return true;
    }
    if !allow_dev_loopback {
        return false;
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    if rest.contains('/') {
        return false;
    }
    if rest == "localhost" || rest == "127.0.0.1" {
        return true;
    }
    if let Some(port_str) = rest
        .strip_prefix("localhost:")
        .or_else(|| rest.strip_prefix("127.0.0.1:"))
    {
        return is_valid_nonzero_port(port_str);
    }
    false
}

/// Allows ONLY native WebView origins in release builds, plus local HTTP loopback dev origins in debug builds.
pub(crate) fn is_allowed_embedded_origin(origin: &str) -> bool {
    #[cfg(debug_assertions)]
    let allow_dev_loopback = true;
    #[cfg(not(debug_assertions))]
    let allow_dev_loopback = false;
    is_allowed_embedded_origin_with_dev_loopback(origin, allow_dev_loopback)
}

fn is_safe_path_segment(seg: &str) -> bool {
    if seg.is_empty() || seg.len() > 256 || seg == "." || seg == ".." || seg.contains("..") {
        return false;
    }
    !seg.bytes()
        .any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%' | 0x00..=0x1f | 0x7f))
}

fn validate_path_segment(seg: &str, field: &str) -> Result<(), (StatusCode, Json<Value>)> {
    if is_safe_path_segment(seg) {
        Ok(())
    } else {
        Err(api_err(
            StatusCode::BAD_REQUEST,
            format!("invalid {field}: contains disallowed path characters"),
        ))
    }
}

const INFRA_SECRET_KEYS: [&str; 4] = ["auth_token", "token", "pairing_token", "peer_auth_token"];

fn strip_infra_secret_fields(val: &mut Value) {
    if let Some(obj) = val.as_object_mut() {
        for key in INFRA_SECRET_KEYS {
            obj.remove(key);
        }
        if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
            for key in INFRA_SECRET_KEYS {
                meta.remove(key);
            }
        }
    }
}

fn redact_managed_infra_secrets(val: &Value) -> Value {
    let mut copy = val.clone();
    strip_infra_secret_fields(&mut copy);
    copy
}

/// Selects the bearer token to send to a remote peer without ever leaking the global OIDC
/// `id_token` to non-OIDC (`pairing_token` / `disabled`) peers or over non-bearer-safe transports.
fn select_peer_bearer_token<'a>(
    peer: &'a ResolvedPeer,
    global_oidc_token: Option<&'a str>,
    bearer_safe: bool,
) -> Option<&'a str> {
    if !bearer_safe {
        return None;
    }
    match peer.auth_mode {
        PeerAuthMode::Disabled => None,
        PeerAuthMode::PairingToken => peer.auth_token.as_deref(),
        PeerAuthMode::Auto => peer.auth_token.as_deref().or(global_oidc_token),
        PeerAuthMode::Oidc => global_oidc_token.or(peer.auth_token.as_deref()),
    }
}

fn sanitize_attachment_content_type(raw: Option<&str>) -> &'static str {
    let media_type = raw
        .and_then(|s| s.split(';').next())
        .map(|s| s.trim().to_ascii_lowercase());
    match media_type.as_deref() {
        Some("image/png") => "image/png",
        Some("image/jpeg" | "image/jpg") => "image/jpeg",
        Some("image/webp") => "image/webp",
        Some("image/gif") => "image/gif",
        Some("image/svg+xml") => "image/svg+xml",
        Some("application/pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn sanitize_attachment_disposition(filename: &str) -> String {
    let safe: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(128)
        .collect();
    if safe.is_empty() || safe == "." || safe == ".." {
        "attachment".to_string()
    } else {
        format!("attachment; filename=\"{safe}\"")
    }
}

async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes as u64 {
            return Err(format!("response exceeded maximum size ({max_bytes} bytes)"));
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading response body: {e}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response exceeded maximum size ({max_bytes} bytes)"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn enforce_persisted_state_bounds(state: &mut PersistedCoreState) {
    if state.events.len() > 4000 {
        let drop_n = state.events.len() - 4000;
        state.events.drain(0..drop_n);
    }
    if state.waiting_prompts.len() > MAX_WAITING_PROMPTS {
        let drop_n = state.waiting_prompts.len() - MAX_WAITING_PROMPTS;
        state.waiting_prompts.drain(0..drop_n);
    }
    state
        .idempotency_ack_order
        .retain(|k| state.idempotency_acks.contains_key(k));
    while state.idempotency_acks.len() > MAX_IDEMPOTENCY_ACKS {
        if !state.idempotency_ack_order.is_empty() {
            let oldest = state.idempotency_ack_order.remove(0);
            state.idempotency_acks.remove(&oldest);
        } else if let Some(any_key) = state.idempotency_acks.keys().next().cloned() {
            state.idempotency_acks.remove(&any_key);
        } else {
            break;
        }
    }
}

/// Enforces that incoming `Host` / `:authority` targets loopback only, blocking DNS rebinding.
pub(crate) fn is_loopback_host_header(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "127.0.0.1" || lower == "localhost" || lower == "[::1]" {
        return true;
    }
    if let Some(port_str) = lower
        .strip_prefix("127.0.0.1:")
        .or_else(|| lower.strip_prefix("localhost:"))
        .or_else(|| lower.strip_prefix("[::1]:"))
    {
        return is_valid_nonzero_port(port_str);
    }
    false
}

fn extract_loopback_query_token(query: Option<&str>) -> Option<&str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "loopback_token" && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

#[derive(Default)]
struct PeerSseLineBuffer {
    buf: Vec<u8>,
}

impl PeerSseLineBuffer {
    fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<String>, ()> {
        if self.buf.len().saturating_add(chunk.len()) > MAX_PEER_SSE_BUFFER_BYTES {
            self.buf.clear();
            return Err(());
        }
        self.buf.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let mut raw = &self.buf[..nl];
            if raw.last() == Some(&b'\r') {
                raw = &raw[..raw.len() - 1];
            }
            lines.push(String::from_utf8_lossy(raw).into_owned());
            self.buf.drain(..=nl);
        }
        Ok(lines)
    }
}

#[derive(Clone)]
pub struct EmbeddedCoreState {
    instance_id: String,
    loopback_token: String,
    state_path: PathBuf,
    inner: Arc<Mutex<PersistedCoreState>>,
    event_tx: broadcast::Sender<CoreEvent>,
    auth_token: Arc<Mutex<Option<String>>>,
    agent_routes: Arc<Mutex<BoundedPeerRoutes>>,
    approval_routes: Arc<Mutex<BoundedPeerRoutes>>,
    agents_swr: Arc<Mutex<HashMap<String, (Instant, Vec<Value>)>>>,
    peer_probe_cache: Arc<Mutex<HashMap<String, PeerProbeCacheEntry>>>,
    http: HardenedPeerHttp,
}

static GLOBAL_CORE: OnceLock<Mutex<Option<(String, EmbeddedCoreState)>>> = OnceLock::new();

fn global_core_slot() -> &'static Mutex<Option<(String, EmbeddedCoreState)>> {
    GLOBAL_CORE.get_or_init(|| Mutex::new(None))
}

impl EmbeddedCoreState {
    fn open(data_dir: &Path) -> Self {
        let _ = ensure_private_dir(data_dir);
        let state_path = data_dir.join("embedded-core-state.json");
        let mut persisted = std::fs::read_to_string(&state_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedCoreState>(&raw).ok())
            .unwrap_or_default();
        enforce_persisted_state_bounds(&mut persisted);
        if !persisted.account_profile.is_object() {
            persisted.account_profile = json!({
                "onboarding_completed": true,
                "client_only": true,
            });
        }
        let (event_tx, _) = broadcast::channel(1024);
        let http = HardenedPeerHttp::build(Some(Duration::from_secs(12)))
            .expect("failed to construct hardened embedded core HTTP clients");
        Self {
            instance_id: Uuid::now_v7().to_string(),
            loopback_token: generate_loopback_token(),
            state_path,
            inner: Arc::new(Mutex::new(persisted)),
            event_tx,
            auth_token: Arc::new(Mutex::new(None)),
            agent_routes: Arc::new(Mutex::new(BoundedPeerRoutes::new(MAX_ROUTE_ENTRIES))),
            approval_routes: Arc::new(Mutex::new(BoundedPeerRoutes::new(MAX_ROUTE_ENTRIES))),
            agents_swr: Arc::new(Mutex::new(HashMap::new())),
            peer_probe_cache: Arc::new(Mutex::new(HashMap::new())),
            http,
        }
    }

    pub fn loopback_token(&self) -> &str {
        &self.loopback_token
    }

    fn save_locked(&self, guard: &PersistedCoreState) {
        let Ok(bytes) = serde_json::to_vec(guard) else {
            return;
        };
        let Some(parent) = self.state_path.parent() else {
            return;
        };
        let _ = ensure_private_dir(parent);
        let mut rnd = [0u8; 8];
        if getrandom::getrandom(&mut rnd).is_err() {
            let u = Uuid::new_v4();
            rnd.copy_from_slice(&u.as_bytes()[..8]);
        }
        let mut suffix = String::with_capacity(16);
        for b in rnd {
            let _ = write!(&mut suffix, "{b:02x}");
        }
        let tmp = parent.join(format!("embedded-core-state.{suffix}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let write_res = opts.open(&tmp).and_then(|mut file| {
            use std::io::Write;
            file.write_all(&bytes)?;
            file.sync_all()
        });
        if write_res.is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            if std::fs::rename(&tmp, &self.state_path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    fn latest_seq(&self) -> i64 {
        self.inner
            .lock()
            .map(|g| g.latest_seq)
            .unwrap_or(0)
    }

    fn set_auth_token(&self, tok: Option<String>) {
        if let Ok(mut g) = self.auth_token.lock() {
            *g = tok.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        }
    }

    fn current_auth_token(&self, headers: Option<&HeaderMap>) -> Option<String> {
        if let Some(h) = headers {
            if let Some(raw) = h.get("authorization").and_then(|v| v.to_str().ok()) {
                if let Some(tok) = raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer ")) {
                    let trimmed = tok.trim();
                    if !trimmed.is_empty()
                        && !constant_time_eq(trimmed.as_bytes(), self.loopback_token.as_bytes())
                    {
                        self.set_auth_token(Some(trimmed.to_string()));
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
        self.auth_token
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    fn append_event(
        &self,
        event_type: impl Into<String>,
        entity_id: Option<String>,
        project_id: Option<String>,
        payload: Value,
    ) -> CoreEvent {
        let ev = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.latest_seq += 1;
            let ev = CoreEvent {
                seq: g.latest_seq,
                event_id: Uuid::now_v7().to_string(),
                event_type: event_type.into(),
                entity_id,
                project_id,
                payload,
                created_at: Utc::now().to_rfc3339(),
            };
            g.events.push(ev.clone());
            if g.events.len() > 4000 {
                let drop_n = g.events.len() - 4000;
                g.events.drain(0..drop_n);
            }
            self.save_locked(&g);
            ev
        };
        let _ = self.event_tx.send(ev.clone());
        ev
    }

    fn peer_candidate_urls(infra: &Value) -> Vec<String> {
        let mut out = Vec::new();
        let mut push_url = |raw: &str| {
            let clean = raw.trim().trim_end_matches('/').to_string();
            if (clean.starts_with("http://") || clean.starts_with("https://"))
                && !out.contains(&clean)
            {
                out.push(clean);
            }
        };
        // Prioritize explicit Core Daemon endpoints (`:8420`) over legacy infra endpoints (`:8430`).
        if let Some(meta) = infra.get("metadata").and_then(Value::as_object) {
            if let Some(des) = meta.get("daemon_endpoints").and_then(Value::as_str) {
                for part in des.split([',', ';', '\n']) {
                    push_url(part);
                }
            }
            if let Some(de) = meta.get("daemon_endpoint").and_then(Value::as_str) {
                push_url(de);
            }
        }
        if let Some(arr) = infra.get("endpoints").and_then(Value::as_array) {
            for item in arr {
                if let Some(u) = item.get("url").and_then(Value::as_str) {
                    push_url(u);
                }
            }
        }
        if let Some(ep) = infra.get("endpoint").and_then(Value::as_str) {
            push_url(ep);
        }
        out
    }

    fn peer_auth_mode(infra: &Value) -> PeerAuthMode {
        let raw = infra
            .get("metadata")
            .and_then(|m| m.get("daemon_auth_mode"))
            .and_then(Value::as_str)
            .or_else(|| infra.get("auth_mode").and_then(Value::as_str))
            .map(|s| s.trim().to_ascii_lowercase());
        match raw.as_deref() {
            Some("oidc") => PeerAuthMode::Oidc,
            Some("pairing_token" | "token") => PeerAuthMode::PairingToken,
            Some("disabled" | "none" | "off") => PeerAuthMode::Disabled,
            _ => PeerAuthMode::Auto,
        }
    }

    fn invalidate_peer_cache(&self, infra_id: &str) {
        if let Ok(mut cache) = self.peer_probe_cache.lock() {
            cache.remove(infra_id);
        }
    }

    async fn probe_first_healthy_peer_url(
        &self,
        infra_id: String,
        infra_name: String,
        urls: Vec<String>,
        peer_token: Option<String>,
        auth_mode: PeerAuthMode,
    ) -> Option<ResolvedPeer> {
        let mut probes = FuturesUnordered::new();
        let mut has_bearer_safe_candidates = false;
        for (idx, base) in urls.into_iter().take(MAX_CANDIDATE_URLS_PER_PEER).enumerate() {
            let probe_url = format!("{base}/healthz");
            let Ok(parsed) = crate::private_http::validate_private_http_url(&probe_url) else {
                continue;
            };
            let bearer_safe = crate::private_http::is_safe_for_bearer_auth(&parsed);
            if bearer_safe {
                has_bearer_safe_candidates = true;
            }
            // Enforce strict loopback/mesh-VPN DNS resolution when probing bearer-safe `http://`
            // candidates (e.g. `*.ts.net`, `*.netbird.cloud`, `localhost`) so DNS spoofing to an
            // RFC1918 LAN IP is rejected during peer discovery itself.
            let client = self
                .http
                .client_for_url(&parsed, bearer_safe && parsed.scheme() == "http")
                .clone();
            let self_id = self.instance_id.clone();
            probes.push(async move {
                let Ok(Ok(resp)) = tokio::time::timeout(
                    Duration::from_millis(1200),
                    client.get(parsed).send(),
                )
                .await
                else {
                    return None;
                };
                if !resp.status().is_success() {
                    return None;
                }
                let Ok(Ok(bytes)) = tokio::time::timeout(
                    Duration::from_millis(1200),
                    read_bounded_bytes(resp, MAX_HEALTH_JSON_BYTES),
                )
                .await
                else {
                    return None;
                };
                let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
                    return None;
                };
                if body.get("instance_id").and_then(Value::as_str) == Some(self_id.as_str()) {
                    return None;
                }
                if body.get("ok").and_then(Value::as_bool) != Some(true) {
                    return None;
                }
                let version = body
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                Some((idx, base, version, bearer_safe))
            });
        }

        // Never allow a non-bearer-safe plaintext LAN candidate to short-circuit the probe race
        // ahead of HTTPS / mesh VPN candidates (even if the responder claims `auth_required: false`).
        let mut winners: Vec<(usize, String, Option<String>, bool)> = Vec::new();
        let mut grace_deadline: Option<tokio::time::Instant> = None;
        loop {
            let next_item = if let Some(deadline) = grace_deadline {
                match tokio::time::timeout_at(deadline, probes.next()).await {
                    Ok(item) => item,
                    Err(_) => break,
                }
            } else {
                probes.next().await
            };
            let Some(res) = next_item else {
                break;
            };
            let Some((idx, base_url, version, bearer_safe)) = res else {
                continue;
            };
            winners.push((idx, base_url, version, bearer_safe));
            if (bearer_safe && idx == 0) || (!has_bearer_safe_candidates && idx == 0) {
                break;
            }
            let target_grace =
                tokio::time::Instant::now() + Duration::from_millis(if bearer_safe { 150 } else { 450 });
            grace_deadline = Some(match grace_deadline {
                Some(existing) if bearer_safe => existing.min(target_grace),
                Some(existing) => existing,
                None => target_grace,
            });
        }

        // Always prefer healthy bearer-safe (HTTPS / Tailscale / NetBird / loopback) endpoints over
        // plaintext RFC1918 LAN endpoints regardless of responder claims.
        winners.sort_by_key(|(idx, _, _, bearer_safe)| (!*bearer_safe, *idx));
        let (_, base_url, version, _) = winners.into_iter().next()?;
        Some(ResolvedPeer {
            infra_id,
            infra_name,
            base_url,
            auth_token: peer_token,
            auth_mode,
            version,
        })
    }

    async fn discover_peers(&self) -> Vec<ResolvedPeer> {
        let infras = self
            .inner
            .lock()
            .map(|g| g.managed_infras.clone())
            .unwrap_or_default();
        let now = Instant::now();
        let mut resolved = Vec::new();
        let mut futs = Vec::new();
        for inf in infras {
            let id = inf
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if id.is_empty() {
                continue;
            }
            let name = inf
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let urls = Self::peer_candidate_urls(&inf);
            let peer_token = inf
                .get("auth_token")
                .or_else(|| inf.get("token"))
                .or_else(|| inf.get("pairing_token"))
                .or_else(|| inf.get("peer_auth_token"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let auth_mode = Self::peer_auth_mode(&inf);

            let cached = self.peer_probe_cache.lock().ok().and_then(|cache| {
                cache.get(&id).and_then(|entry| {
                    if now < entry.expires_at
                        && entry.urls == urls
                        && entry.infra_name == name
                        && entry.auth_token == peer_token
                        && entry.auth_mode == auth_mode
                    {
                        Some(entry.peer.clone())
                    } else {
                        None
                    }
                })
            });
            if let Some(hit) = cached {
                if let Some(peer) = hit {
                    resolved.push(peer);
                }
                continue;
            }

            let st = self.clone();
            futs.push(async move {
                let found = st
                    .probe_first_healthy_peer_url(
                        id.clone(),
                        name.clone(),
                        urls.clone(),
                        peer_token.clone(),
                        auth_mode,
                    )
                    .await;
                let ttl = if found.is_some() {
                    PEER_CACHE_ONLINE_TTL
                } else {
                    PEER_CACHE_OFFLINE_TTL
                };
                if let Some(ref peer) = found {
                    if let Some(ref ver) = peer.version {
                        if let Ok(mut g) = st.inner.lock() {
                            if let Some(item) = g
                                .managed_infras
                                .iter_mut()
                                .find(|i| i.get("id").and_then(Value::as_str) == Some(id.as_str()))
                            {
                                if let Some(obj) = item.as_object_mut() {
                                    let changed =
                                        obj.get("version").and_then(Value::as_str) != Some(ver.as_str());
                                    if changed {
                                        obj.insert("version".into(), Value::String(ver.clone()));
                                        obj.insert("health".into(), Value::String("healthy".into()));
                                        st.save_locked(&g);
                                    }
                                }
                            }
                        }
                    }
                }
                if let Ok(mut cache) = st.peer_probe_cache.lock() {
                    cache.insert(
                        id,
                        PeerProbeCacheEntry {
                            urls,
                            infra_name: name,
                            auth_token: peer_token,
                            auth_mode,
                            peer: found.clone(),
                            expires_at: Instant::now() + ttl,
                        },
                    );
                }
                found
            });
        }
        resolved.extend(futures_util::future::join_all(futs).await.into_iter().flatten());
        resolved
    }

    async fn find_peer_by_infra(&self, infra_id: &str) -> Option<ResolvedPeer> {
        self.discover_peers()
            .await
            .into_iter()
            .find(|p| p.infra_id == infra_id)
    }

    async fn proxy_peer_json(
        &self,
        peer: &ResolvedPeer,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        token: Option<&str>,
    ) -> Result<Value, String> {
        self.proxy_peer_json_with_timeout(peer, method, path, body, token, None)
            .await
    }

    async fn proxy_peer_json_with_timeout(
        &self,
        peer: &ResolvedPeer,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        token: Option<&str>,
        timeout_override: Option<Duration>,
    ) -> Result<Value, String> {
        let url = format!("{}{}", peer.base_url, path);
        let parsed = crate::private_http::validate_private_http_url(&url)
            .map_err(|e| format!("blocked peer '{}' URL: {e}", peer.infra_name))?;
        let attach_bearer = crate::private_http::is_safe_for_bearer_auth(&parsed);
        let selected_tok = select_peer_bearer_token(peer, token, attach_bearer);
        let require_mesh_strict = parsed.scheme() == "http" && selected_tok.is_some();
        let mut req = self
            .http
            .client_for_url(&parsed, require_mesh_strict)
            .request(method, parsed)
            .header("X-MetroDeck-Client-Version", env!("CARGO_PKG_VERSION"));
        if let Some(t) = timeout_override {
            req = req.timeout(t);
        }
        if let Some(tok) = selected_tok {
            req = req.bearer_auth(tok);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if let Ok(mut cache) = self.peer_probe_cache.lock() {
                    if let Some(entry) = cache.get(&peer.infra_id) {
                        if entry
                            .peer
                            .as_ref()
                            .map(|p| p.base_url == peer.base_url)
                            .unwrap_or(false)
                        {
                            cache.remove(&peer.infra_id);
                        }
                    }
                }
                return Err(format!("peer '{}' unreachable: {e}", peer.infra_name));
            }
        };
        let status = resp.status();
        let bytes = read_bounded_bytes(resp, MAX_PEER_JSON_BYTES)
            .await
            .map_err(|e| format!("peer '{}' response error: {e}", peer.infra_name))?;
        let val = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = val
                .get("error")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| format!("peer '{}' returned HTTP {status}", peer.infra_name));
            return Err(msg);
        }
        Ok(val)
    }

    async fn drain_waiting_prompts_for_peer(&self, peer: &ResolvedPeer) -> usize {
        let matching: Vec<QueuedRemotePrompt> = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut ready = Vec::new();
            let mut keep = Vec::new();
            for item in g.waiting_prompts.drain(..) {
                if item.infra_id == peer.infra_id {
                    ready.push(item);
                } else {
                    keep.push(item);
                }
            }
            g.waiting_prompts = keep;
            if !ready.is_empty() {
                self.save_locked(&g);
            }
            ready
        };
        if matching.is_empty() {
            return 0;
        }
        let tok = self.current_auth_token(None);
        let mut flushed = 0usize;
        let mut failed = Vec::new();
        for item in matching {
            if !is_safe_path_segment(&item.agent_id) {
                continue;
            }
            let payload = json!({
                "prompt": item.prompt,
                "source": format!("{}:embedded_core_flush", item.source),
            });
            let path = format!("/api/v1/agents/{}/prompt", item.agent_id);
            match self
                .proxy_peer_json(peer, reqwest::Method::POST, &path, Some(&payload), tok.as_deref())
                .await
            {
                Ok(_) => {
                    flushed += 1;
                    self.append_event(
                        "agent.prompted",
                        Some(item.agent_id.clone()),
                        None,
                        json!({
                            "agent_id": item.agent_id,
                            "infra_id": peer.infra_id,
                            "flushed_from_subway_queue": true,
                        }),
                    );
                }
                Err(_) => failed.push(item),
            }
        }
        if !failed.is_empty() {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            failed.extend(g.waiting_prompts.drain(..));
            g.waiting_prompts = failed;
            enforce_persisted_state_bounds(&mut g);
            self.save_locked(&g);
        }
        flushed
    }
}

fn spawn_embedded_peer_relay(state: EmbeddedCoreState) {
    tokio::spawn(async move {
        let cursors: Arc<Mutex<HashMap<String, i64>>> = Arc::new(Mutex::new(HashMap::new()));
        let mut tasks: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        let poll_ms = std::env::var("AE_EMBEDDED_CORE_POLL_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|ms| ms.max(100))
            .unwrap_or(2500);

        loop {
            tasks.retain(|_, h| !h.is_finished());
            let peers = state.discover_peers().await;
            for peer in peers {
                if tasks.contains_key(&peer.infra_id) {
                    continue;
                }
                let st = state.clone();
                let cur = Arc::clone(&cursors);
                let id = peer.infra_id.clone();
                let h = tokio::spawn(async move {
                    let _ = st.drain_waiting_prompts_for_peer(&peer).await;
                    let start_seq = {
                        let existing = cur.lock().ok().and_then(|g| g.get(&peer.infra_id).copied());
                        if let Some(s) = existing {
                            s
                        } else {
                            let s = st
                                .proxy_peer_json(
                                    &peer,
                                    reqwest::Method::GET,
                                    "/healthz",
                                    None,
                                    None,
                                )
                                .await
                                .ok()
                                .and_then(|v| v.get("latest_seq").and_then(Value::as_i64))
                                .unwrap_or(0);
                            if let Ok(mut g) = cur.lock() {
                                g.insert(peer.infra_id.clone(), s);
                            }
                            s
                        }
                    };

                    let url = format!(
                        "{}/api/v1/events/stream?after_seq={start_seq}&local_only=true",
                        peer.base_url
                    );
                    let Ok(parsed_url) = crate::private_http::validate_private_http_url(&url) else {
                        return;
                    };
                    let attach_bearer = crate::private_http::is_safe_for_bearer_auth(&parsed_url);
                    let global_tok = st.current_auth_token(None);
                    let selected_tok = select_peer_bearer_token(
                        &peer,
                        global_tok.as_deref(),
                        attach_bearer,
                    )
                    .map(str::to_string);
                    let resolver = if parsed_url.scheme() == "http" && selected_tok.is_some() {
                        crate::private_http::PrivateHttpSafeDnsResolver::new_strict_mesh_or_loopback()
                    } else {
                        crate::private_http::PrivateHttpSafeDnsResolver::new(
                            parsed_url.scheme() == "http",
                        )
                    };
                    let stream_client = match reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .no_proxy()
                        .connect_timeout(Duration::from_secs(2))
                        .dns_resolver(Arc::new(resolver))
                        .build()
                    {
                        Ok(c) => c,
                        Err(_) => return,
                    };
                    let mut req = stream_client
                        .get(parsed_url)
                        .header("accept", "text/event-stream");
                    if let Some(tok) = selected_tok {
                        req = req.bearer_auth(tok);
                    }
                    let Ok(mut resp) = req.send().await else {
                        return;
                    };
                    if !resp.status().is_success() {
                        return;
                    }
                    let mut line_buf = PeerSseLineBuffer::default();
                    loop {
                        match tokio::time::timeout(Duration::from_secs(35), resp.chunk()).await {
                            Ok(Ok(Some(chunk))) => {
                                let Ok(lines) = line_buf.push_chunk(&chunk) else {
                                    break;
                                };
                                for line in lines {
                                    let Some(raw) = line.strip_prefix("data:") else {
                                        continue;
                                    };
                                    let Ok(ev) = serde_json::from_str::<Value>(raw.trim()) else {
                                        continue;
                                    };
                                    if let Some(seq) = ev.get("seq").and_then(Value::as_i64) {
                                        if let Ok(mut g) = cur.lock() {
                                            let e = g.entry(peer.infra_id.clone()).or_insert(0);
                                            if seq > *e {
                                                *e = seq;
                                            }
                                        }
                                    }
                                    let ev_type = ev
                                        .get("event_type")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string();
                                    if !(ev_type.starts_with("agent.")
                                        || ev_type.starts_with("approval.")
                                        || ev_type == "entity.status_changed")
                                    {
                                        continue;
                                    }
                                    let entity_id = ev
                                        .get("entity_id")
                                        .and_then(Value::as_str)
                                        .map(String::from);
                                    let project_id = ev
                                        .get("project_id")
                                        .and_then(Value::as_str)
                                        .map(String::from);
                                    if ev_type.starts_with("agent.") {
                                        if let Some(ref aid) = entity_id {
                                            let owned = st
                                                .agent_routes
                                                .lock()
                                                .map(|mut routes| routes.upsert_owned(aid, peer.clone()))
                                                .unwrap_or(false);
                                            if !owned {
                                                continue;
                                            }
                                        }
                                    } else if ev_type.starts_with("approval.") {
                                        if let Some(ref aid) = entity_id {
                                            let owned = st
                                                .approval_routes
                                                .lock()
                                                .map(|mut routes| routes.upsert_owned(aid, peer.clone()))
                                                .unwrap_or(false);
                                            if !owned {
                                                continue;
                                            }
                                        }
                                    }
                                    let mut payload =
                                        ev.get("payload").cloned().unwrap_or_else(|| json!({}));
                                    if let Some(obj) = payload.as_object_mut() {
                                        obj.insert(
                                            "infra_id".to_string(),
                                            Value::String(peer.infra_id.clone()),
                                        );
                                        obj.insert(
                                            "_relayed_from_infra_id".to_string(),
                                            Value::String(peer.infra_id.clone()),
                                        );
                                    }
                                    st.append_event(ev_type, entity_id, project_id, payload);
                                }
                            }
                            _ => break,
                        }
                    }
                });
                tasks.insert(id, h);
            }
            tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        }
    });
}

// -----------------------------------------------------------------------------
// HTTP / SSE Handlers
// -----------------------------------------------------------------------------

type ApiRes = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

async fn handle_health(State(st): State<EmbeddedCoreState>) -> ApiRes {
    Ok(Json(json!({
        "ok": true,
        "service": "metrodeck",
        "instance_id": st.instance_id,
        "auth_mode": "disabled",
        "auth_required": false,
        "client_only": true,
        "can_host_local_sessions": false,
        "embedded_mobile_core": true,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol_version": 1,
        "latest_seq": st.latest_seq(),
        "time": Utc::now().to_rfc3339(),
    })))
}

async fn handle_local_infra(State(st): State<EmbeddedCoreState>) -> ApiRes {
    Ok(Json(json!({
        "ok": true,
        "client_only": true,
        "can_host_local_sessions": false,
        "enabled": false,
        "instance_id": st.instance_id,
        "detail": "Embedded mobile Core (read-only local hosting; sessions run on remote infra machines)",
    })))
}

async fn handle_overview(State(st): State<EmbeddedCoreState>) -> ApiRes {
    let (latest_seq, projects_n, open_tasks_n) = {
        let g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        let open = g
            .tasks
            .iter()
            .filter(|t| t.get("status").and_then(Value::as_str) != Some("done"))
            .count();
        (g.latest_seq, g.projects.len(), open)
    };
    Ok(Json(json!({
        "server_time": Utc::now().to_rfc3339(),
        "latest_seq": latest_seq,
        "infra_nodes": [],
        "pending_approvals": 0,
        "active_agents": 0,
        "active_projects": projects_n,
        "open_tasks": open_tasks_n,
        "registered_tools": 0,
    })))
}

async fn handle_list_projects(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let mut items = st
        .inner
        .lock()
        .map(|g| g.projects.clone())
        .unwrap_or_default();
    let mut seen: HashSet<String> = items
        .iter()
        .filter_map(|p| p.get("id").and_then(Value::as_str).map(String::from))
        .collect();
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let futs = peers.into_iter().map(|peer| {
        let st_c = st.clone();
        let tok_c = tok.clone();
        async move {
            st_c.proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/projects?local_only=true",
                None,
                tok_c.as_deref(),
            )
            .await
        }
    });
    for res in futures_util::future::join_all(futs).await {
        if let Ok(val) = res {
            if let Some(arr) = val.get("projects").and_then(Value::as_array) {
                for p in arr {
                    let pid = p.get("id").and_then(Value::as_str).unwrap_or_default();
                    if !pid.is_empty() && seen.insert(pid.to_string()) {
                        items.push(p.clone());
                    }
                }
            }
        }
    }
    Ok(Json(json!({ "projects": items })))
}

async fn handle_create_project(
    State(st): State<EmbeddedCoreState>,
    Json(mut body): Json<Value>,
) -> ApiRes {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "project name is required"))?
        .to_string();
    let now = Utc::now().to_rfc3339();
    let id = format!("proj_{}", Uuid::now_v7().simple());
    if let Some(obj) = body.as_object_mut() {
        obj.insert("id".into(), Value::String(id.clone()));
        obj.insert("name".into(), Value::String(name));
        obj.entry("description".to_string())
            .or_insert_with(|| Value::String(String::new()));
        obj.insert("created_at".into(), Value::String(now.clone()));
        obj.insert("updated_at".into(), Value::String(now));
    }
    {
        let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.projects.push(body.clone());
        st.save_locked(&g);
    }
    let ev = st.append_event("project.created", Some(id), None, body.clone());
    Ok(Json(json!({ "project": body, "seq": ev.seq })))
}

async fn handle_delete_project(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
) -> ApiRes {
    {
        let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.projects
            .retain(|p| p.get("id").and_then(Value::as_str) != Some(id.as_str()));
        st.save_locked(&g);
    }
    let ev = st.append_event("project.deleted", Some(id.clone()), None, json!({ "id": id }));
    Ok(Json(json!({ "ok": true, "deleted": id, "seq": ev.seq })))
}

async fn handle_list_tasks(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let mut items = st.inner.lock().map(|g| g.tasks.clone()).unwrap_or_default();
    let mut seen: HashSet<String> = items
        .iter()
        .filter_map(|t| t.get("id").and_then(Value::as_str).map(String::from))
        .collect();
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let futs = peers.into_iter().map(|peer| {
        let st_c = st.clone();
        let tok_c = tok.clone();
        async move {
            st_c.proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/tasks",
                None,
                tok_c.as_deref(),
            )
            .await
        }
    });
    for res in futures_util::future::join_all(futs).await {
        if let Ok(val) = res {
            if let Some(arr) = val.get("tasks").and_then(Value::as_array) {
                for t in arr {
                    let tid = t.get("id").and_then(Value::as_str).unwrap_or_default();
                    if !tid.is_empty() && seen.insert(tid.to_string()) {
                        items.push(t.clone());
                    }
                }
            }
        }
    }
    Ok(Json(json!({ "tasks": items })))
}

async fn handle_list_managed_infras(State(st): State<EmbeddedCoreState>) -> ApiRes {
    let mut items = st
        .inner
        .lock()
        .map(|g| g.managed_infras.clone())
        .unwrap_or_default();
    let mut resolved_endpoints = serde_json::Map::new();
    if let Ok(cache) = st.peer_probe_cache.lock() {
        for item in &mut items {
            let Some(id) = item.get("id").and_then(Value::as_str).map(String::from) else {
                continue;
            };
            if let Some(entry) = cache.get(&id) {
                if let Some(obj) = item.as_object_mut() {
                    if let Some(ref peer) = entry.peer {
                        obj.insert("health".into(), Value::String("healthy".into()));
                        if let Some(ref ver) = peer.version {
                            obj.insert("version".into(), Value::String(ver.clone()));
                        }
                        resolved_endpoints.insert(
                            id,
                            json!({
                                "url": peer.base_url,
                                "kind": if peer.base_url.contains(".ts.net") || peer.base_url.contains("100.") { "tailscale" } else { "lan" },
                                "online": true,
                            }),
                        );
                    } else {
                        obj.insert("health".into(), Value::String("offline".into()));
                    }
                }
            }
        }
    }
    for item in &mut items {
        strip_infra_secret_fields(item);
    }
    Ok(Json(json!({
        "infras": items,
        "resolved_endpoints": resolved_endpoints,
    })))
}

async fn handle_upsert_managed_infra(
    State(st): State<EmbeddedCoreState>,
    Json(mut body): Json<Value>,
) -> ApiRes {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("infra_{}", Uuid::now_v7().simple()));
    if let Some(obj) = body.as_object_mut() {
        obj.insert("id".into(), Value::String(id.clone()));
    }
    {
        let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = g
            .managed_infras
            .iter()
            .position(|i| i.get("id").and_then(Value::as_str) == Some(id.as_str()))
        {
            // Preserve existing secret tokens if the incoming update omits those keys
            // (since list/upsert responses strip secret fields).
            if let (Some(prev_obj), Some(next_obj)) = (
                g.managed_infras[pos].as_object(),
                body.as_object_mut(),
            ) {
                for key in INFRA_SECRET_KEYS {
                    if !next_obj.contains_key(key) {
                        if let Some(existing_val) = prev_obj.get(key) {
                            next_obj.insert(key.to_string(), existing_val.clone());
                        }
                    }
                }
            }
            g.managed_infras[pos] = body.clone();
        } else {
            g.managed_infras.push(body.clone());
        }
        st.save_locked(&g);
    }
    st.invalidate_peer_cache(&id);
    let sanitized = redact_managed_infra_secrets(&body);
    let ev = st.append_event("infra.managed_upserted", Some(id), None, sanitized.clone());
    Ok(Json(json!({ "infra": sanitized, "seq": ev.seq })))
}

async fn handle_delete_managed_infra(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
) -> ApiRes {
    {
        let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.managed_infras
            .retain(|i| i.get("id").and_then(Value::as_str) != Some(id.as_str()));
        st.save_locked(&g);
    }
    if let Ok(mut routes) = st.agent_routes.lock() {
        routes.remove_infra(&id);
    }
    if let Ok(mut routes) = st.approval_routes.lock() {
        routes.remove_infra(&id);
    }
    st.invalidate_peer_cache(&id);
    let ev = st.append_event("infra.managed_deleted", Some(id.clone()), None, json!({ "id": id }));
    Ok(Json(json!({ "ok": true, "deleted": id, "seq": ev.seq })))
}

async fn handle_list_agents(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let mut fresh_map: HashMap<String, Vec<Value>> = HashMap::new();
    let futs = peers.into_iter().map(|peer| {
        let st_c = st.clone();
        let tok_c = tok.clone();
        async move {
            let res = st_c
                .proxy_peer_json(
                    &peer,
                    reqwest::Method::GET,
                    "/api/v1/agents?local_only=true",
                    None,
                    tok_c.as_deref(),
                )
                .await;
            (peer, res)
        }
    });
    for (peer, res) in futures_util::future::join_all(futs).await {
        if let Ok(val) = res {
            let raw_items = val
                .get("agents")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut owned_items = Vec::with_capacity(raw_items.len());
            for mut item in raw_items {
                if let Some(aid) = item.get("entity_id").and_then(Value::as_str).map(String::from) {
                    let owned = st
                        .agent_routes
                        .lock()
                        .map(|mut routes| routes.upsert_owned(&aid, peer.clone()))
                        .unwrap_or(false);
                    if !owned {
                        continue;
                    }
                }
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("infra_id".to_string(), Value::String(peer.infra_id.clone()));
                }
                owned_items.push(item);
            }
            fresh_map.insert(peer.infra_id.clone(), owned_items);
        }
    }

    let now = Instant::now();
    let mut merged = Vec::new();
    let mut seen_ids = HashSet::new();
    if let Ok(mut swr) = st.agents_swr.lock() {
        for (iid, list) in fresh_map {
            swr.insert(iid, (now, list));
        }
        swr.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < Duration::from_secs(300));
        for (_, list) in swr.values() {
            for item in list {
                let aid = item
                    .get("entity_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !aid.is_empty() && seen_ids.insert(aid) {
                    merged.push(item.clone());
                }
            }
        }
    }
    Ok(Json(json!({ "agents": merged })))
}

async fn handle_spawn_agent(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiRes {
    let tok = st.current_auth_token(Some(&headers));
    let target_infra = body
        .get("infra_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local-pc"));
    let Some(infra_id) = target_infra else {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "This device runs a client-only MetroDeck Core and cannot spawn local sessions — choose a remote infra machine.",
        ));
    };
    let Some(peer) = st.find_peer_by_infra(infra_id).await else {
        return Err(api_err(
            StatusCode::BAD_GATEWAY,
            format!("Target compute machine '{infra_id}' is currently offline."),
        ));
    };
    // Strip client-side routing fields so the remote daemon spawns the session locally on itself
    // (mirroring `peer_federation::spawn_agent_on_peer`).
    let mut forwarded = body.clone();
    if let Some(obj) = forwarded.as_object_mut() {
        obj.remove("infra_id");
        obj.remove("host_id");
        obj.remove("sandbox_id");
        obj.insert("execution_target".into(), Value::String("native".into()));
        obj.remove("execution_distro");
    }
    let mut res = st
        .proxy_peer_json_with_timeout(
            &peer,
            reqwest::Method::POST,
            "/api/v1/agents",
            Some(&forwarded),
            tok.as_deref(),
            Some(Duration::from_secs(20)),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    if let Some(agent_obj) = res.get_mut("agent").and_then(Value::as_object_mut) {
        agent_obj.insert("infra_id".into(), Value::String(peer.infra_id.clone()));
        agent_obj.insert("host_id".into(), Value::String(peer.infra_id.clone()));
        if let Some(aid) = agent_obj.get("entity_id").and_then(Value::as_str) {
            if let Ok(mut routes) = st.agent_routes.lock() {
                let _ = routes.upsert_owned(aid, peer);
            }
        }
    }
    Ok(Json(res))
}

async fn resolve_agent_peer(st: &EmbeddedCoreState, agent_id: &str) -> Option<ResolvedPeer> {
    if !is_safe_path_segment(agent_id) {
        return None;
    }
    if let Ok(routes) = st.agent_routes.lock() {
        if let Some(p) = routes.get(agent_id) {
            return Some(p);
        }
    }
    // Fallback: refresh from reachable peers once
    let peers = st.discover_peers().await;
    let tok = st.current_auth_token(None);
    for peer in peers {
        if let Ok(val) = st
            .proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/agents?local_only=1",
                None,
                tok.as_deref(),
            )
            .await
        {
            if let Some(arr) = val.get("agents").and_then(Value::as_array) {
                for item in arr {
                    if item.get("entity_id").and_then(Value::as_str) == Some(agent_id) {
                        let owned = st
                            .agent_routes
                            .lock()
                            .map(|mut routes| routes.upsert_owned(agent_id, peer.clone()))
                            .unwrap_or(false);
                        if owned {
                            return Some(peer);
                        }
                    }
                }
            }
        }
    }
    None
}

async fn handle_prompt_agent(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    let tok = st.current_auth_token(Some(&headers));
    let prompt_text = body
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let source = body
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("mobile_embedded_core")
        .to_string();

    if let Some(peer) = resolve_agent_peer(&st, &id).await {
        match st
            .proxy_peer_json(
                &peer,
                reqwest::Method::POST,
                &format!("/api/v1/agents/{id}/prompt"),
                Some(&body),
                tok.as_deref(),
            )
            .await
        {
            Ok(res) => return Ok(Json(res)),
            Err(_) => {
                // Peer unreachable in subway -> durably queue for automatic flush on reconnect!
                let qitem = QueuedRemotePrompt {
                    id: format!("q_{}", Uuid::now_v7().simple()),
                    agent_id: id.clone(),
                    infra_id: peer.infra_id.clone(),
                    prompt: prompt_text,
                    source,
                    queued_at: Utc::now().to_rfc3339(),
                    command_id: None,
                };
                {
                    let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if g.waiting_prompts.len() >= MAX_WAITING_PROMPTS {
                        return Err(api_err(
                            StatusCode::TOO_MANY_REQUESTS,
                            format!(
                                "offline prompt queue limit ({MAX_WAITING_PROMPTS}) reached"
                            ),
                        ));
                    }
                    g.waiting_prompts.push(qitem.clone());
                    st.save_locked(&g);
                }
                let ev = st.append_event(
                    "agent.queue_updated",
                    Some(id.clone()),
                    None,
                    json!({
                        "agent_id": id,
                        "waiting_for_infra": peer.infra_id,
                        "queued_id": qitem.id,
                    }),
                );
                return Ok(Json(json!({
                    "ok": true,
                    "result": {
                        "queued": true,
                        "waiting_for_infra": peer.infra_id,
                        "queued_id": qitem.id,
                    },
                    "seq": ev.seq,
                })));
            }
        }
    }
    Err(api_err(
        StatusCode::NOT_FOUND,
        format!("No remote compute node found hosting agent '{id}'"),
    ))
}

async fn handle_proxy_agent_get(
    st: &EmbeddedCoreState,
    id: &str,
    suffix: &str,
    headers: &HeaderMap,
) -> ApiRes {
    validate_path_segment(id, "agent_id")?;
    let tok = st.current_auth_token(Some(headers));
    let Some(peer) = resolve_agent_peer(st, id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found on any reachable peer")));
    };
    let res = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::GET,
            &format!("/api/v1/agents/{id}{suffix}"),
            None,
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_agent_transcript(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    let mut encoded_url = reqwest::Url::parse("http://localhost/transcript")
        .expect("static valid transcript URL");
    {
        let mut pairs = encoded_url.query_pairs_mut();
        for (k, v) in q {
            if k.eq_ignore_ascii_case("loopback_token") {
                continue;
            }
            pairs.append_pair(&k, &v);
        }
    }
    let suffix = match encoded_url.query() {
        Some(qs) if !qs.is_empty() => format!("/transcript?{qs}"),
        _ => "/transcript".to_string(),
    };
    handle_proxy_agent_get(&st, &id, &suffix, &headers).await
}

async fn handle_agent_background(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiRes {
    handle_proxy_agent_get(&st, &id, "/background", &headers).await
}

async fn handle_agent_queue(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    let local_waiting: Vec<Value> = st
        .inner
        .lock()
        .map(|g| {
            g.waiting_prompts
                .iter()
                .filter(|q| q.agent_id == id)
                .map(|q| {
                    json!({
                        "id": q.id,
                        "prompt": q.prompt,
                        "source": q.source,
                        "queued_at": q.queued_at,
                        "waiting_for_infra": q.infra_id,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if let Ok(Json(mut remote)) = handle_proxy_agent_get(&st, &id, "/queue", &headers).await {
        if let Some(arr) = remote.get_mut("items").and_then(Value::as_array_mut) {
            arr.extend(local_waiting);
        }
        return Ok(Json(remote));
    }
    Ok(Json(json!({ "agent_id": id, "items": local_waiting })))
}

async fn handle_agent_tmux_ensure(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    let tok = st.current_auth_token(Some(&headers));
    let Some(peer) = resolve_agent_peer(&st, &id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found")));
    };
    let mut val = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::POST,
            &format!("/api/v1/agents/{id}/tmux/ensure"),
            None,
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    strip_infra_secret_fields(&mut val);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("peer_base_url".into(), Value::String(peer.base_url.clone()));
        obj.insert("peer_infra_id".into(), Value::String(peer.infra_id.clone()));
    }
    Ok(Json(val))
}

async fn handle_agent_action_post(
    st: &EmbeddedCoreState,
    id: &str,
    suffix: &str,
    headers: &HeaderMap,
    body: Option<Value>,
) -> ApiRes {
    validate_path_segment(id, "agent_id")?;
    let tok = st.current_auth_token(Some(headers));
    let Some(peer) = resolve_agent_peer(st, id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found")));
    };
    let res = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::POST,
            &format!("/api/v1/agents/{id}{suffix}"),
            body.as_ref(),
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_agent_interrupt(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiRes {
    handle_agent_action_post(&st, &id, "/interrupt", &headers, None).await
}

async fn handle_agent_shutdown(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiRes {
    handle_agent_action_post(&st, &id, "/shutdown", &headers, None).await
}

async fn handle_agent_tmux_recover(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    let tok = st.current_auth_token(Some(&headers));
    let Some(peer) = resolve_agent_peer(&st, &id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found")));
    };
    let payload = body.map(|Json(v)| v).unwrap_or_else(|| json!({ "force": true }));
    let res = st
        .proxy_peer_json_with_timeout(
            &peer,
            reqwest::Method::POST,
            &format!("/api/v1/agents/{id}/tmux/recover"),
            Some(&payload),
            tok.as_deref(),
            Some(Duration::from_secs(55)),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_agent_rename(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    let tok = st.current_auth_token(Some(&headers));
    let Some(peer) = resolve_agent_peer(&st, &id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found")));
    };
    let res = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::PATCH,
            &format!("/api/v1/agents/{id}"),
            Some(&body),
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_update_agent_queue_item(
    State(st): State<EmbeddedCoreState>,
    AxumPath((id, queue_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    validate_path_segment(&queue_id, "queue_id")?;
    let new_prompt = body
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(prompt_text) = new_prompt {
        let mut updated_local = false;
        if let Ok(mut g) = st.inner.lock() {
            if let Some(item) = g
                .waiting_prompts
                .iter_mut()
                .find(|w| w.agent_id == id && w.id == queue_id)
            {
                item.prompt = prompt_text.to_string();
                updated_local = true;
                st.save_locked(&g);
            }
        }
        if updated_local {
            return Ok(Json(json!({ "ok": true, "id": queue_id, "prompt": prompt_text })));
        }
    }
    let tok = st.current_auth_token(Some(&headers));
    let Some(peer) = resolve_agent_peer(&st, &id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found")));
    };
    let res = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::PATCH,
            &format!("/api/v1/agents/{id}/queue/{queue_id}"),
            Some(&body),
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_delete_agent_queue_item(
    State(st): State<EmbeddedCoreState>,
    AxumPath((id, queue_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    validate_path_segment(&queue_id, "queue_id")?;
    let mut removed_local = false;
    if let Ok(mut g) = st.inner.lock() {
        let before = g.waiting_prompts.len();
        g.waiting_prompts
            .retain(|w| !(w.agent_id == id && w.id == queue_id));
        if g.waiting_prompts.len() != before {
            removed_local = true;
            st.save_locked(&g);
        }
    }
    if removed_local {
        return Ok(Json(json!({ "ok": true, "deleted": queue_id })));
    }
    let tok = st.current_auth_token(Some(&headers));
    let Some(peer) = resolve_agent_peer(&st, &id).await else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("agent '{id}' not found")));
    };
    let res = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::DELETE,
            &format!("/api/v1/agents/{id}/queue/{queue_id}"),
            None,
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_send_queued_prompt_now(
    State(st): State<EmbeddedCoreState>,
    AxumPath((id, queue_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> ApiRes {
    validate_path_segment(&id, "agent_id")?;
    validate_path_segment(&queue_id, "queue_id")?;
    handle_agent_action_post(
        &st,
        &id,
        &format!("/queue/{queue_id}/send_now"),
        &headers,
        None,
    )
    .await
}

async fn handle_upload_agent_attachment(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiRes {
    handle_agent_action_post(&st, &id, "/attachments", &headers, Some(body)).await
}

async fn handle_get_agent_attachment(
    State(st): State<EmbeddedCoreState>,
    AxumPath((agent_id, filename)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Result<(StatusCode, [(axum::http::header::HeaderName, String); 4], Vec<u8>), (StatusCode, Json<Value>)> {
    validate_path_segment(&agent_id, "agent_id")?;
    validate_path_segment(&filename, "filename")?;
    let tok = st.current_auth_token(Some(&headers));
    let Some(peer) = resolve_agent_peer(&st, &agent_id).await else {
        return Err(api_err(
            StatusCode::NOT_FOUND,
            format!("agent '{agent_id}' not found"),
        ));
    };
    let url = format!("{}/api/v1/attachments/{agent_id}/{filename}", peer.base_url);
    let parsed = crate::private_http::validate_private_http_url(&url)
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("blocked attachment URL: {e}")))?;
    let attach_bearer = crate::private_http::is_safe_for_bearer_auth(&parsed);
    let selected_tok = select_peer_bearer_token(&peer, tok.as_deref(), attach_bearer);
    let require_mesh_strict = parsed.scheme() == "http" && selected_tok.is_some();
    let mut req = st
        .http
        .client_for_url(&parsed, require_mesh_strict)
        .get(parsed);
    if let Some(t) = selected_tok {
        req = req.bearer_auth(t);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("attachment proxy failed: {e}")))?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ctype = sanitize_attachment_content_type(
        resp.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    )
    .to_string();
    let disposition = sanitize_attachment_disposition(&filename);
    let bytes = read_bounded_bytes(resp, MAX_ATTACHMENT_BYTES)
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("attachment body read failed: {e}")))?;
    Ok((
        status,
        [
            (header::CONTENT_TYPE, ctype),
            (header::CONTENT_DISPOSITION, disposition),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox".to_string(),
            ),
        ],
        bytes,
    ))
}

async fn handle_list_clawtree_sessions(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let mut out = Vec::new();
    let futs = peers.into_iter().map(|peer| {
        let st_c = st.clone();
        let tok_c = tok.clone();
        async move {
            st_c.proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/clawtree/sessions?local_only=true",
                None,
                tok_c.as_deref(),
            )
            .await
        }
    });
    for res in futures_util::future::join_all(futs).await {
        if let Ok(val) = res {
            if let Some(arr) = val.get("sessions").and_then(Value::as_array) {
                out.extend(arr.iter().cloned());
            }
        }
    }
    Ok(Json(json!({ "sessions": out })))
}

async fn handle_link_account(
    State(st): State<EmbeddedCoreState>,
    Json(body): Json<Value>,
) -> ApiRes {
    if let Some(id_tok) = body
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        st.set_auth_token(Some(id_tok.to_string()));
    }
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("google")
        .to_string();
    let email = body
        .get("email")
        .and_then(Value::as_str)
        .map(String::from);
    let display_name = body
        .get("display_name")
        .and_then(Value::as_str)
        .map(String::from);
    let linked_entry = json!({
        "id": format!("acct_{}", Uuid::now_v7().simple()),
        "provider": provider,
        "email": email,
        "display_name": display_name,
        "is_primary": true,
    });
    let profile = {
        let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(obj) = g.account_profile.as_object_mut() {
            if let Some(ref em) = email {
                obj.insert("primary_email".into(), Value::String(em.clone()));
            }
            if let Some(ref dn) = display_name {
                obj.insert("display_name".into(), Value::String(dn.clone()));
            }
            let arr = obj
                .entry("linked_accounts".to_string())
                .or_insert_with(|| json!([]));
            if let Some(list) = arr.as_array_mut() {
                let exists = list.iter().any(|a| {
                    a.get("provider").and_then(Value::as_str) == Some(provider.as_str())
                        && a.get("email").and_then(Value::as_str) == email.as_deref()
                });
                if !exists {
                    list.push(linked_entry);
                }
            }
        }
        st.save_locked(&g);
        g.account_profile.clone()
    };
    Ok(Json(json!({ "ok": true, "profile": profile })))
}

async fn handle_list_approvals(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let mut out = Vec::new();
    for peer in peers {
        if let Ok(val) = st
            .proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/approvals?local_only=true",
                None,
                tok.as_deref(),
            )
            .await
        {
            if let Some(arr) = val.get("approvals").and_then(Value::as_array) {
                for item in arr {
                    if let Some(aid) = item.get("id").and_then(Value::as_str) {
                        let owned = st
                            .approval_routes
                            .lock()
                            .map(|mut routes| routes.upsert_owned(aid, peer.clone()))
                            .unwrap_or(false);
                        if !owned {
                            continue;
                        }
                    }
                    out.push(item.clone());
                }
            }
        }
    }
    Ok(Json(json!({ "approvals": out })))
}

async fn handle_decide_approval(
    State(st): State<EmbeddedCoreState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiRes {
    validate_path_segment(&id, "approval_id")?;
    let tok = st.current_auth_token(Some(&headers));
    let peer = st
        .approval_routes
        .lock()
        .ok()
        .and_then(|g| g.get(&id));
    let Some(peer) = peer else {
        return Err(api_err(StatusCode::NOT_FOUND, format!("approval '{id}' not found")));
    };
    let res = st
        .proxy_peer_json(
            &peer,
            reqwest::Method::POST,
            &format!("/api/v1/approvals/{id}/decide"),
            Some(&body),
            tok.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
}

async fn handle_list_integrations(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let mut flat = Vec::new();
    let mut peer_blocks = Vec::new();
    for peer in peers {
        if let Ok(val) = st
            .proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/integrations?local_only=true",
                None,
                tok.as_deref(),
            )
            .await
        {
            let items = val
                .get("integrations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for mut item in items.clone() {
                if let Some(meta) = item
                    .as_object_mut()
                    .and_then(|o| o.entry("metadata").or_insert_with(|| json!({})).as_object_mut())
                {
                    meta.insert("infra_id".into(), Value::String(peer.infra_id.clone()));
                    meta.insert("infra_name".into(), Value::String(peer.infra_name.clone()));
                    meta.insert("read_only_peer".into(), Value::String("true".into()));
                }
                flat.push(item);
            }
            peer_blocks.push(json!({
                "infra_id": peer.infra_id,
                "infra_name": peer.infra_name,
                "integrations": items,
            }));
        }
    }
    Ok(Json(json!({
        "integrations": flat,
        "peer_integrations": peer_blocks,
        "active_logins": [],
        "isolated_from_host_user": true,
        "client_only": true,
    })))
}

async fn handle_usage_summary(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
) -> ApiRes {
    let tok = st.current_auth_token(Some(&headers));
    let peers = st.discover_peers().await;
    let mut subscriptions = Vec::new();
    let mut api_integrations = Vec::new();
    let mut total_spend = 0.0f64;
    for peer in peers {
        if let Ok(val) = st
            .proxy_peer_json(
                &peer,
                reqwest::Method::GET,
                "/api/v1/usage/summary?local_only=true",
                None,
                tok.as_deref(),
            )
            .await
        {
            if let Some(arr) = val.get("subscriptions").and_then(Value::as_array) {
                subscriptions.extend(arr.iter().cloned());
            }
            if let Some(arr) = val.get("api_integrations").and_then(Value::as_array) {
                for item in arr {
                    total_spend += item.get("spend_usd").and_then(Value::as_f64).unwrap_or(0.0);
                    api_integrations.push(item.clone());
                }
            }
        }
    }
    Ok(Json(json!({
        "generated_at": Utc::now().to_rfc3339(),
        "subscriptions": subscriptions,
        "api_integrations": api_integrations,
        "api_cost_bar": {
            "total_spend_usd": total_spend,
            "monthly_budget_usd": 100.0,
            "used_pct": (total_spend / 100.0 * 100.0).min(100.0),
            "segments": [],
        },
    })))
}

async fn handle_get_profile(State(st): State<EmbeddedCoreState>) -> ApiRes {
    let profile = st
        .inner
        .lock()
        .map(|g| g.account_profile.clone())
        .unwrap_or_else(|_| json!({}));
    Ok(Json(json!({ "profile": profile, "client_only": true })))
}

async fn handle_put_profile(
    State(st): State<EmbeddedCoreState>,
    Json(body): Json<Value>,
) -> ApiRes {
    let updated = {
        let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(dst), Some(src)) = (g.account_profile.as_object_mut(), body.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        st.save_locked(&g);
        g.account_profile.clone()
    };
    Ok(Json(json!({ "ok": true, "profile": updated })))
}

async fn handle_batch_sync(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> ApiRes {
    let _ = st.current_auth_token(Some(&headers));
    let after_seq = req.get("after_seq").and_then(Value::as_i64).unwrap_or(0);
    let limit = req
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    let commands = req
        .get("commands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if commands.len() > MAX_SYNC_COMMANDS_PER_BATCH {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!(
                "sync batch exceeded maximum of {MAX_SYNC_COMMANDS_PER_BATCH} commands"
            ),
        ));
    }

    let mut acks = Vec::with_capacity(commands.len());
    for cmd in commands {
        let cmd_id = cmd
            .get("command_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !cmd_id.is_empty() {
            if let Ok(g) = st.inner.lock() {
                if let Some(cached) = g.idempotency_acks.get(&cmd_id) {
                    acks.push(cached.clone());
                    continue;
                }
            }
        }
        let action = cmd.get("action").cloned().unwrap_or(Value::Null);
        let action_type = action
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let ack = match action_type {
            "create_project" => match handle_create_project(State(st.clone()), Json(action)).await {
                Ok(Json(v)) => json!({
                    "command_id": cmd_id,
                    "ok": true,
                    "seq": v.get("seq").and_then(Value::as_i64).unwrap_or(0),
                    "result": v,
                }),
                Err((_, Json(e))) => json!({
                    "command_id": cmd_id,
                    "ok": false,
                    "error": e.get("error").and_then(Value::as_str).unwrap_or("create_project failed"),
                }),
            },
            "spawn_agent" => {
                match handle_spawn_agent(State(st.clone()), headers.clone(), Json(action)).await {
                    Ok(Json(v)) => json!({ "command_id": cmd_id, "ok": true, "result": v }),
                    Err((_, Json(e))) => json!({
                        "command_id": cmd_id,
                        "ok": false,
                        "error": e.get("error").and_then(Value::as_str).unwrap_or("spawn_agent failed"),
                    }),
                }
            }
            "prompt_agent" => {
                let aid = action
                    .get("agent_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let prompt_req = action.get("request").cloned().unwrap_or_else(|| json!({}));
                match handle_prompt_agent(
                    State(st.clone()),
                    AxumPath(aid),
                    headers.clone(),
                    Json(prompt_req),
                )
                .await
                {
                    Ok(Json(v)) => json!({
                        "command_id": cmd_id,
                        "ok": true,
                        "seq": v.get("seq").and_then(Value::as_i64).unwrap_or(0),
                        "result": v.get("result").cloned().unwrap_or(v),
                    }),
                    Err((_, Json(e))) => json!({
                        "command_id": cmd_id,
                        "ok": false,
                        "error": e.get("error").and_then(Value::as_str).unwrap_or("prompt_agent failed"),
                    }),
                }
            }
            "decide_approval" => {
                let aid = action
                    .get("approval_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let dec = action.get("decision").cloned().unwrap_or_else(|| json!({}));
                match handle_decide_approval(
                    State(st.clone()),
                    AxumPath(aid),
                    headers.clone(),
                    Json(dec),
                )
                .await
                {
                    Ok(Json(v)) => json!({ "command_id": cmd_id, "ok": true, "result": v }),
                    Err((_, Json(e))) => json!({
                        "command_id": cmd_id,
                        "ok": false,
                        "error": e.get("error").and_then(Value::as_str).unwrap_or("decide_approval failed"),
                    }),
                }
            }
            _ => json!({ "command_id": cmd_id, "ok": true, "result": { "client_only_noop": true } }),
        };

        if !cmd_id.is_empty() && ack.get("ok").and_then(Value::as_bool) == Some(true) {
            let mut g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !g.idempotency_acks.contains_key(&cmd_id) {
                g.idempotency_ack_order.push(cmd_id.clone());
            }
            g.idempotency_acks.insert(cmd_id, ack.clone());
            enforce_persisted_state_bounds(&mut g);
            st.save_locked(&g);
        }
        acks.push(ack);
    }

    let (events, latest_seq, has_more) = {
        let g = st.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matching: Vec<CoreEvent> = g
            .events
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect();
        let has_more = matching.len() > limit;
        let slice: Vec<CoreEvent> = matching.into_iter().take(limit).collect();
        (slice, g.latest_seq, has_more)
    };

    Ok(Json(json!({
        "server_time": Utc::now().to_rfc3339(),
        "acks": acks,
        "events": events,
        "latest_seq": latest_seq,
        "has_more": has_more,
    })))
}

#[derive(Debug, Deserialize)]
struct SseQuery {
    #[serde(default)]
    after_seq: Option<i64>,
}

fn build_live_event_stream(
    rx: broadcast::Receiver<CoreEvent>,
    last_replayed: i64,
) -> impl Stream<Item = Result<Event, Infallible>> {
    BroadcastStream::new(rx)
        .take_while(|msg| {
            // Terminate cleanly on broadcast lag so the SSE client reconnects from
            // `lastSeenSeq` and replays missed events from persisted state without gaps.
            std::future::ready(!matches!(msg, Err(BroadcastStreamRecvError::Lagged(_))))
        })
        .filter_map(move |msg| {
            let out = match msg {
                Ok(ev) if ev.seq > last_replayed => {
                    let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
                    Some(Ok::<Event, Infallible>(
                        Event::default()
                            .id(ev.seq.to_string())
                            .event(ev.event_type)
                            .data(data),
                    ))
                }
                _ => None,
            };
            std::future::ready(out)
        })
}

async fn handle_event_stream(
    State(st): State<EmbeddedCoreState>,
    headers: HeaderMap,
    Query(q): Query<SseQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let header_cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok());
    let start_after = q.after_seq.or(header_cursor).unwrap_or(0);

    let rx = st.event_tx.subscribe();
    let backlog: Vec<CoreEvent> = st
        .inner
        .lock()
        .map(|g| {
            g.events
                .iter()
                .filter(|e| e.seq > start_after)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let last_replayed = backlog.last().map(|e| e.seq).unwrap_or(start_after);

    let ready = stream::once(std::future::ready(Ok::<Event, Infallible>(
        Event::default().comment("connected"),
    )));
    let replay = stream::iter(backlog.into_iter().map(|ev| {
        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
        Ok::<Event, Infallible>(
            Event::default()
                .id(ev.seq.to_string())
                .event(ev.event_type)
                .data(data),
        )
    }));
    let live = build_live_event_stream(rx, last_replayed);

    Sse::new(ready.chain(replay).chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(12))
            .text("keepalive"),
    )
}

async fn empty_list(key: &'static str) -> Json<Value> {
    Json(json!({ key: [] }))
}

async fn embedded_host_and_origin_middleware(req: Request<Body>, next: Next) -> Response {
    let host_value = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().authority().map(|a| a.as_str()));
    match host_value {
        Some(h) if is_loopback_host_header(h) => {}
        _ => {
            return api_err(
                StatusCode::FORBIDDEN,
                "Forbidden: embedded core accepts loopback Host headers only",
            )
            .into_response();
        }
    }

    if let Some(origin_hdr) = req.headers().get(header::ORIGIN) {
        let allowed = origin_hdr
            .to_str()
            .map(is_allowed_embedded_origin)
            .unwrap_or(false);
        if !allowed {
            return api_err(
                StatusCode::FORBIDDEN,
                "Forbidden: origin not permitted for embedded core",
            )
            .into_response();
        }
    }

    next.run(req).await
}

async fn embedded_loopback_auth_middleware(
    State(st): State<EmbeddedCoreState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if req.method() == Method::OPTIONS {
        return next.run(req).await;
    }
    let path = req.uri().path();
    if path == "/health" || path == "/healthz" {
        return next.run(req).await;
    }

    let expected = st.loopback_token.as_bytes();
    let mut authorized = false;

    if let Some(tok) = req
        .headers()
        .get(LOOPBACK_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if constant_time_eq(tok.as_bytes(), expected) {
            authorized = true;
        }
    }
    let allow_query_token = path == "/api/v1/events/stream" || path.ends_with("/ws");
    if !authorized && allow_query_token {
        if let Some(tok) = extract_loopback_query_token(req.uri().query()) {
            if constant_time_eq(tok.as_bytes(), expected) {
                authorized = true;
            }
        }
    }
    if !authorized {
        if let Some(raw) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            if let Some(tok) = raw
                .strip_prefix("Bearer ")
                .or_else(|| raw.strip_prefix("bearer "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if constant_time_eq(tok.as_bytes(), expected) {
                    authorized = true;
                }
            }
        }
    }

    if !authorized {
        return api_err(
            StatusCode::UNAUTHORIZED,
            "Unauthorized: valid MetroDeck loopback token required",
        )
        .into_response();
    }

    next.run(req).await
}

pub fn build_embedded_router(state: EmbeddedCoreState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin: &HeaderValue, _req| {
            origin
                .to_str()
                .map(is_allowed_embedded_origin)
                .unwrap_or(false)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(AllowHeaders::mirror_request());
    Router::new()
        .route("/healthz", get(handle_health))
        .route("/health", get(handle_health))
        .route("/api/v1/sync", post(handle_batch_sync))
        .route("/api/v1/events/stream", get(handle_event_stream))
        .route("/api/v1/overview", get(handle_overview))
        .route("/api/v1/local-infra", get(handle_local_infra))
        .route("/api/v1/projects", get(handle_list_projects).post(handle_create_project))
        .route("/api/v1/projects/{id}", delete(handle_delete_project))
        .route("/api/v1/tasks", get(handle_list_tasks))
        .route(
            "/api/v1/infra/managed",
            get(handle_list_managed_infras).post(handle_upsert_managed_infra),
        )
        .route("/api/v1/infra/managed/{id}", delete(handle_delete_managed_infra))
        .route("/api/v1/infras", get(handle_list_managed_infras))
        .route("/api/v1/infras/connect", post(handle_upsert_managed_infra))
        .route("/api/v1/infras/{id}", delete(handle_delete_managed_infra))
        .route("/api/v1/agents", get(handle_list_agents).post(handle_spawn_agent))
        .route("/api/v1/agents/spawn", post(handle_spawn_agent))
        .route(
            "/api/v1/agents/{id}",
            patch(handle_agent_rename).delete(handle_agent_shutdown),
        )
        .route("/api/v1/agents/{id}/prompt", post(handle_prompt_agent))
        .route("/api/v1/agents/{id}/transcript", get(handle_agent_transcript))
        .route("/api/v1/agents/{id}/background", get(handle_agent_background))
        .route("/api/v1/agents/{id}/queue", get(handle_agent_queue))
        .route(
            "/api/v1/agents/{id}/queue/{queue_id}",
            patch(handle_update_agent_queue_item).delete(handle_delete_agent_queue_item),
        )
        .route(
            "/api/v1/agents/{id}/queue/{queue_id}/send_now",
            post(handle_send_queued_prompt_now),
        )
        .route("/api/v1/agents/{id}/attachments", post(handle_upload_agent_attachment))
        .route("/api/v1/attachments/{agent_id}/{filename}", get(handle_get_agent_attachment))
        .route("/api/v1/agents/{id}/tmux/ensure", post(handle_agent_tmux_ensure))
        .route("/api/v1/agents/{id}/tmux/recover", post(handle_agent_tmux_recover))
        .route("/api/v1/agents/{id}/interrupt", post(handle_agent_interrupt))
        .route("/api/v1/agents/{id}/shutdown", post(handle_agent_shutdown))
        .route("/api/v1/agents/{id}/rename", patch(handle_agent_rename))
        .route("/api/v1/approvals", get(handle_list_approvals))
        .route("/api/v1/approvals/{id}/decide", post(handle_decide_approval))
        .route("/api/v1/integrations", get(handle_list_integrations))
        .route("/api/v1/usage/summary", get(handle_usage_summary))
        .route("/api/v1/usage/refresh", post(handle_usage_summary))
        .route("/api/v1/account/profile", get(handle_get_profile).put(handle_put_profile))
        .route("/api/v1/account/link", post(handle_link_account))
        .route("/api/v1/storage/status", get(|| async { Json(json!({ "config": { "backend": "client_cloud" } })) }))
        .route("/api/v1/entities", get(|| empty_list("entities")))
        .route("/api/v1/infra", get(|| empty_list("infra_nodes")))
        .route("/api/v1/hosts", get(|| empty_list("hosts")))
        .route("/api/v1/tools", get(|| empty_list("tools")))
        .route("/api/v1/permissions", get(|| empty_list("rules")))
        .route("/api/v1/notifications", get(|| empty_list("notifications")))
        .route("/api/v1/clawtree/sessions", get(handle_list_clawtree_sessions))
        .route("/api/v1/mcps", get(|| empty_list("mcps")))
        .route("/api/v1/extensions", get(|| async { Json(json!({ "installed": [], "catalog": [] })) }))
        .route("/api/v1/secrets/projects", get(|| async { Json(json!({ "secrets": [], "external_clis": [] })) }))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state,
            embedded_loopback_auth_middleware,
        ))
        .layer(cors)
        .layer(middleware::from_fn(embedded_host_and_origin_middleware))
}

/// Start the embedded client-only core on loopback (`127.0.0.1:8420`, falling back to an
/// ephemeral port if 8420 is occupied) and launch its background peer SSE relay.
pub async fn start_embedded_core_in_dir(data_dir: PathBuf, preferred_port: u16) -> Result<(String, EmbeddedCoreState), String> {
    let bind_preferred = format!("127.0.0.1:{preferred_port}");
    let listener = match TcpListener::bind(&bind_preferred).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("failed to bind embedded client-only core on loopback: {e}"))?,
    };
    let addr = listener
        .local_addr()
        .map_err(|e| format!("embedded core local_addr error: {e}"))?;
    let url = format!("http://{addr}");
    let state = EmbeddedCoreState::open(&data_dir);
    spawn_embedded_peer_relay(state.clone());

    let app = build_embedded_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    Ok((url, state))
}

#[cfg(mobile)]
pub fn spawn_startup_embedded_core(data_dir: PathBuf) {
    tauri::async_runtime::spawn(async move {
        let already = global_core_slot()
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(u, _)| u.clone()));
        if already.is_some() {
            return;
        }
        if let Ok((url, st)) = start_embedded_core_in_dir(data_dir, 8420).await {
            if let Ok(mut guard) = global_core_slot().lock() {
                *guard = Some((url, st));
            }
        }
    });
}

#[tauri::command]
pub fn get_embedded_core_status() -> EmbeddedCoreStatus {
    let active = global_core_slot()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|(u, st)| (u.clone(), st.loopback_token().to_string())));
    #[cfg(mobile)]
    let supported = true;
    #[cfg(not(mobile))]
    let supported = false;

    let (active_url, loopback_token) = match active {
        Some((u, tok)) => (Some(u), Some(tok)),
        None => (None, None),
    };

    EmbeddedCoreStatus {
        supported,
        running: active_url.is_some(),
        client_only: true,
        can_host_local_sessions: false,
        url: active_url.clone(),
        loopback_token,
        detail: if let Some(u) = active_url {
            format!("Embedded client-only Core running on {u}")
        } else if supported {
            "Embedded client-only Core starting…".to_string()
        } else {
            "Desktop runs the full local metrodeck-daemon Core".to_string()
        },
    }
}

#[tauri::command]
pub async fn ensure_embedded_core(app: tauri::AppHandle) -> Result<EmbeddedCoreStatus, String> {
    #[cfg(not(mobile))]
    {
        let _ = app;
        return Err(
            "Embedded client-only Core is only supported on mobile platforms; desktop runs metrodeck-daemon"
                .to_string(),
        );
    }
    #[cfg(mobile)]
    {
        if let Some((url, tok)) = global_core_slot()
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(u, st)| (u.clone(), st.loopback_token().to_string())))
        {
            return Ok(EmbeddedCoreStatus {
                supported: true,
                running: true,
                client_only: true,
                can_host_local_sessions: false,
                url: Some(url.clone()),
                loopback_token: Some(tok),
                detail: format!("Embedded client-only Core running on {url}"),
            });
        }
        use tauri::Manager;
        let data_dir = app.path().app_data_dir().map_err(|e| {
            format!("unable to resolve private app data directory for embedded core: {e}")
        })?;
        let (url, st) = start_embedded_core_in_dir(data_dir, 8420).await?;
        let tok = st.loopback_token().to_string();
        if let Ok(mut guard) = global_core_slot().lock() {
            *guard = Some((url.clone(), st));
        }
        Ok(EmbeddedCoreStatus {
            supported: true,
            running: true,
            client_only: true,
            can_host_local_sessions: false,
            url: Some(url.clone()),
            loopback_token: Some(tok),
            detail: format!("Embedded client-only Core running on {url}"),
        })
    }
}

#[tauri::command]
pub fn set_embedded_core_auth_token(token: Option<String>) {
    #[cfg(not(mobile))]
    {
        let _ = token;
    }
    #[cfg(mobile)]
    if let Ok(guard) = global_core_slot().lock() {
        if let Some((_, st)) = guard.as_ref() {
            st.set_auth_token(token);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn embedded_core_enforces_client_only_spawns_and_federates_to_remote_peer() {
        let dir = std::env::temp_dir().join(format!("mdt-emb-test-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();

        // Spawn a lightweight mock remote compute peer (simulating Homelab).
        let peer_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let pp_clone = Arc::clone(&peer_prompts);
        let peer_app = Router::new()
            .route(
                "/healthz",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "service": "metrodeck",
                        "instance_id": "mock-homelab-instance",
                        "latest_seq": 1,
                    }))
                }),
            )
            .route(
                "/api/v1/agents",
                get(|| async {
                    Json(json!({
                        "agents": [{
                            "entity_id": "agt-homelab-1",
                            "name": "Homelab Coder",
                            "status": "idle",
                            "runtime": "claude",
                        }]
                    }))
                })
                .post(|Json(req): Json<Value>| async move {
                    // Peer must receive stripped local routing fields (`infra_id` removed)
                    assert!(req.get("infra_id").is_none());
                    Json(json!({
                        "agent": {
                            "entity_id": "agt-homelab-spawned",
                            "name": req.get("name").and_then(Value::as_str).unwrap_or("remote"),
                            "status": "idle",
                        },
                        "seq": 2,
                    }))
                }),
            )
            .route(
                "/api/v1/agents/{id}/tmux/recover",
                post(|AxumPath(id): AxumPath<String>| async move {
                    Json(json!({
                        "ok": true,
                        "agent_id": id,
                        "transport": "acp",
                        "recovered": true,
                    }))
                }),
            )
            .route(
                "/api/v1/agents/{id}/prompt",
                post(move |Json(req): Json<Value>| {
                    let pp = Arc::clone(&pp_clone);
                    async move {
                        if let Some(p) = req.get("prompt").and_then(Value::as_str) {
                            pp.lock().unwrap().push(p.to_string());
                        }
                        Json(json!({ "ok": true, "result": { "dispatched": true }, "seq": 3 }))
                    }
                }),
            )
            .route(
                "/api/v1/events/stream",
                get(|| async {
                    let s = stream::once(std::future::ready(Ok::<Event, Infallible>(
                        Event::default().comment("connected"),
                    )));
                    Sse::new(s)
                }),
            );
        let peer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_url = format!("http://{}", peer_listener.local_addr().unwrap());
        let peer_srv = tokio::spawn(async move {
            let _ = axum::serve(peer_listener, peer_app).await;
        });

        let (core_url, state) = start_embedded_core_in_dir(dir.clone(), 0).await.unwrap();
        let loopback_tok = state.loopback_token().to_string();
        assert_eq!(loopback_tok.len(), 64);
        assert!(loopback_tok.bytes().all(|b| b.is_ascii_hexdigit()));
        let client = reqwest::Client::new();

        // 1. /healthz reports client_only=true, can_host_local_sessions=false without needing a token
        let hz: Value = client
            .get(format!("{core_url}/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hz["client_only"], json!(true));
        assert_eq!(hz["can_host_local_sessions"], json!(false));

        // 2. Local spawn (no remote infra_id) is cleanly rejected with 400
        let bad_spawn = client
            .post(format!("{core_url}/api/v1/agents/spawn"))
            .header(LOOPBACK_TOKEN_HEADER, &loopback_tok)
            .json(&json!({ "name": "local-attempt", "runtime": "claude" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_spawn.status(), reqwest::StatusCode::BAD_REQUEST);

        // 3. Register Homelab peer -> remote spawn + agent listing + prompt forwarding all work!
        let reg = client
            .post(format!("{core_url}/api/v1/infra/managed"))
            .header(LOOPBACK_TOKEN_HEADER, &loopback_tok)
            .json(&json!({
                "id": "homelab",
                "name": "Homelab",
                "endpoint": peer_url,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(reg.status(), reqwest::StatusCode::OK);

        let good_spawn: Value = client
            .post(format!("{core_url}/api/v1/agents"))
            .header(LOOPBACK_TOKEN_HEADER, &loopback_tok)
            .json(&json!({ "name": "remote-coder", "runtime": "claude", "infra_id": "homelab" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(good_spawn["agent"]["entity_id"], json!("agt-homelab-spawned"));
        assert_eq!(good_spawn["agent"]["infra_id"], json!("homelab"));

        let recover_res: Value = client
            .post(format!("{core_url}/api/v1/agents/agt-homelab-spawned/tmux/recover"))
            .header(LOOPBACK_TOKEN_HEADER, &loopback_tok)
            .json(&json!({ "force": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(recover_res["ok"], json!(true));
        assert_eq!(recover_res["transport"], json!("acp"));

        let agents: Value = client
            .get(format!("{core_url}/api/v1/agents"))
            .header(LOOPBACK_TOKEN_HEADER, &loopback_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(agents["agents"][0]["entity_id"], json!("agt-homelab-1"));

        let prompt_res: Value = client
            .post(format!("{core_url}/api/v1/agents/agt-homelab-1/prompt"))
            .header(LOOPBACK_TOKEN_HEADER, &loopback_tok)
            .json(&json!({ "prompt": "hello from embedded mobile core" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(prompt_res["ok"], json!(true));
        assert_eq!(
            peer_prompts.lock().unwrap().as_slice(),
            &["hello from embedded mobile core".to_string()]
        );

        peer_srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn embedded_core_enforces_host_origin_and_loopback_token_auth() {
        let dir = std::env::temp_dir().join(format!("mdt-emb-sec-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let (core_url, state) = start_embedded_core_in_dir(dir.clone(), 0).await.unwrap();
        let tok = state.loopback_token().to_string();
        let client = reqwest::Client::new();

        // Missing token on /api/v1/* -> 401
        let no_tok = client
            .get(format!("{core_url}/api/v1/overview"))
            .send()
            .await
            .unwrap();
        assert_eq!(no_tok.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Wrong token -> 401
        let bad_tok = client
            .get(format!("{core_url}/api/v1/overview"))
            .header(LOOPBACK_TOKEN_HEADER, "deadbeef")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_tok.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Valid X-MetroDeck-Loopback-Token header -> 200
        let ok_hdr = client
            .get(format!("{core_url}/api/v1/overview"))
            .header(LOOPBACK_TOKEN_HEADER, &tok)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_hdr.status(), reqwest::StatusCode::OK);

        // ?loopback_token= query parameter is REJECTED on general REST endpoints (401)
        let bad_query_rest = client
            .get(format!("{core_url}/api/v1/overview?loopback_token={tok}"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_query_rest.status(), reqwest::StatusCode::UNAUTHORIZED);

        // ?loopback_token= query parameter IS allowed strictly on /api/v1/events/stream
        let ok_query_sse = client
            .get(format!("{core_url}/api/v1/events/stream?loopback_token={tok}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_query_sse.status(), reqwest::StatusCode::OK);
        drop(ok_query_sse);

        // Valid Authorization: Bearer <loopback_token> -> 200 AND must NOT overwrite upstream peer auth token
        let ok_bearer = client
            .get(format!("{core_url}/api/v1/overview"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_bearer.status(), reqwest::StatusCode::OK);
        assert!(
            state.current_auth_token(None).is_none(),
            "loopback token must never be stored as upstream peer bearer token"
        );

        // Allowed WebView Origin gets CORS ACAO header (and OPTIONS preflight succeeds without token)
        let preflight = client
            .request(reqwest::Method::OPTIONS, format!("{core_url}/api/v1/overview"))
            .header("origin", "https://tauri.localhost")
            .header("access-control-request-method", "GET")
            .send()
            .await
            .unwrap();
        assert!(preflight.status().is_success());
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://tauri.localhost")
        );

        // Evil Origin -> 403 Forbidden (both GET and OPTIONS)
        let evil_origin = client
            .get(format!("{core_url}/api/v1/overview"))
            .header("origin", "https://evil.example.com")
            .header(LOOPBACK_TOKEN_HEADER, &tok)
            .send()
            .await
            .unwrap();
        assert_eq!(evil_origin.status(), reqwest::StatusCode::FORBIDDEN);

        let evil_preflight = client
            .request(reqwest::Method::OPTIONS, format!("{core_url}/api/v1/overview"))
            .header("origin", "https://evil.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(evil_preflight.status(), reqwest::StatusCode::FORBIDDEN);

        // DNS rebinding Host header -> 403 Forbidden
        let rebind = client
            .get(format!("{core_url}/healthz"))
            .header("host", "rebind.evil.example:8420")
            .send()
            .await
            .unwrap();
        assert_eq!(rebind.status(), reqwest::StatusCode::FORBIDDEN);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn origin_and_host_validators_match_strict_loopback_and_webview_policy() {
        for ok in [
            "tauri://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "capacitor://localhost",
        ] {
            assert!(is_allowed_embedded_origin(ok), "expected allowed origin: {ok}");
            assert!(
                is_allowed_embedded_origin_with_dev_loopback(ok, false),
                "release build should allow {ok}"
            );
        }
        for dev_origin in [
            "http://localhost:1420",
            "http://127.0.0.1:8420",
            "http://localhost",
            "http://127.0.0.1",
        ] {
            assert!(
                is_allowed_embedded_origin_with_dev_loopback(dev_origin, true),
                "debug build should allow {dev_origin}"
            );
            assert!(
                !is_allowed_embedded_origin_with_dev_loopback(dev_origin, false),
                "release build must reject {dev_origin}"
            );
            assert_eq!(
                is_allowed_embedded_origin(dev_origin),
                cfg!(debug_assertions),
                "cfg!(debug_assertions) mismatch for {dev_origin}"
            );
        }
        for bad in [
            "",
            "null",
            "https://evil.com",
            "http://evil.com",
            "http://localhost.evil.com:1420",
            "http://127.0.0.1.evil.com:8420",
            "tauri://localhost:9999",
            "https://tauri.localhost:8443",
            "http://localhost:0",
            "http://localhost:1420/path",
            "http://user@localhost:1420",
        ] {
            assert!(!is_allowed_embedded_origin(bad), "expected rejected origin: {bad}");
            assert!(
                !is_allowed_embedded_origin_with_dev_loopback(bad, true),
                "expected rejected origin even in debug: {bad}"
            );
        }

        for ok in [
            "127.0.0.1",
            "127.0.0.1:8420",
            "localhost",
            "LOCALHOST:8420",
            "[::1]",
            "[::1]:8420",
        ] {
            assert!(is_loopback_host_header(ok), "expected allowed host: {ok}");
        }
        for bad in [
            "",
            "evil.com",
            "192.168.1.50:8420",
            "localhost.evil.com:8420",
            "127.0.0.1:0",
            "127.0.0.1:8420/foo",
            "user@127.0.0.1:8420",
        ] {
            assert!(!is_loopback_host_header(bad), "expected rejected host: {bad}");
        }
    }

    #[tokio::test]
    async fn sse_live_stream_terminates_cleanly_on_broadcast_lag() {
        let (tx, rx) = broadcast::channel::<CoreEvent>(2);
        // Overflow the 2-slot broadcast buffer before polling so receiver sees Lagged(_).
        for seq in 1..=6 {
            let _ = tx.send(CoreEvent {
                seq,
                event_id: format!("ev-{seq}"),
                event_type: "agent.status".to_string(),
                entity_id: None,
                project_id: None,
                payload: json!({ "seq": seq }),
                created_at: Utc::now().to_rfc3339(),
            });
        }
        let live = build_live_event_stream(rx, 0);
        let items: Vec<_> = live.collect().await;
        assert!(
            items.is_empty(),
            "lagged broadcast stream must terminate immediately without skipping missed events"
        );
    }

    #[test]
    fn peer_sse_line_buffer_preserves_split_utf8_and_caps_at_2mib() {
        let mut buf = PeerSseLineBuffer::default();
        // Multi-byte UTF-8 sequence ("你好 — 🚀") split mid-character across TCP chunks
        let line = "data:{\"msg\":\"你好 — 🚀\"}\r\n";
        let raw = line.as_bytes();
        let split_at = raw.len() - 6; // splits inside the 4-byte UTF-8 sequence
        let first = buf.push_chunk(&raw[..split_at]).expect("first chunk");
        assert!(first.is_empty());
        let second = buf.push_chunk(&raw[split_at..]).expect("second chunk");
        assert_eq!(second, vec!["data:{\"msg\":\"你好 — 🚀\"}".to_string()]);

        // Exceeding 2 MiB without a newline must fail closed and clear buffer
        let big = vec![b'a'; 1024 * 1024];
        assert!(buf.push_chunk(&big).is_ok());
        assert!(buf.push_chunk(&big).is_ok());
        assert!(buf.push_chunk(b"x").is_err(), "overflow past 2 MiB must close stream");
        assert!(buf.buf.is_empty(), "buffer cleared on overflow");
    }

    #[tokio::test]
    async fn discover_peers_probes_candidates_in_parallel_and_caches_results() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("mdt-emb-probe-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = EmbeddedCoreState::open(&dir);

        // Slow/hanging mock endpoint (sleeps 3s, exceeding the 1200ms probe timeout)
        let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_url = format!("http://{}", slow_listener.local_addr().unwrap());
        let slow_app = Router::new().route(
            "/healthz",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Json(json!({ "ok": true, "instance_id": "slow" }))
            }),
        );
        let slow_srv = tokio::spawn(async move {
            let _ = axum::serve(slow_listener, slow_app).await;
        });

        // Fast healthy mock endpoint
        let fast_hits = Arc::new(AtomicUsize::new(0));
        let fast_hits_c = Arc::clone(&fast_hits);
        let fast_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fast_url = format!("http://{}", fast_listener.local_addr().unwrap());
        let fast_app = Router::new().route(
            "/healthz",
            get(move || {
                let hits = Arc::clone(&fast_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "ok": true, "instance_id": "fast-peer" }))
                }
            }),
        );
        let fast_srv = tokio::spawn(async move {
            let _ = axum::serve(fast_listener, fast_app).await;
        });

        {
            let mut g = state.inner.lock().unwrap();
            g.managed_infras.push(json!({
                "id": "homelab",
                "name": "Homelab",
                "endpoint": slow_url,
                "metadata": {
                    "daemon_endpoints": format!("{slow_url},{fast_url}")
                }
            }));
        }

        // Parallel probing must early-exit via fast_url well before slow_url's 1200ms timeout!
        let start = Instant::now();
        let peers = state.discover_peers().await;
        let elapsed = start.elapsed();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].base_url, fast_url);
        assert!(
            elapsed < Duration::from_millis(800),
            "parallel probing should early-exit quickly behind slow candidate, took {elapsed:?}"
        );
        assert_eq!(fast_hits.load(Ordering::SeqCst), 1);

        // Second call within TTL must hit cache without re-probing /healthz
        let peers2 = state.discover_peers().await;
        assert_eq!(peers2.len(), 1);
        assert_eq!(peers2[0].base_url, fast_url);
        assert_eq!(
            fast_hits.load(Ordering::SeqCst),
            1,
            "second discover_peers call within TTL must use cached peer"
        );

        slow_srv.abort();
        fast_srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn proxy_peer_json_blocks_disallowed_public_http_and_metadata_urls() {
        let dir = std::env::temp_dir().join(format!("mdt-emb-ssrf-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = EmbeddedCoreState::open(&dir);

        for bad_base in [
            "http://example.com:8420",
            "http://169.254.169.254",
            "https://metadata.google.internal",
        ] {
            let peer = ResolvedPeer {
                infra_id: "bad".into(),
                infra_name: "Bad".into(),
                base_url: bad_base.into(),
                auth_token: Some("secret-token".into()),
                auth_mode: PeerAuthMode::Auto,
                version: None,
            };
            let err = state
                .proxy_peer_json(&peer, reqwest::Method::GET, "/api/v1/agents", None, None)
                .await
                .expect_err("expected disallowed peer URL to be rejected");
            assert!(
                err.contains("blocked peer"),
                "expected blocked peer error for {bad_base}, got: {err}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cors_preflight_allows_client_version_and_loopback_token_headers() {
        let dir = std::env::temp_dir().join(format!("mdt-emb-cors-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let (base_url, _state) = start_embedded_core_in_dir(dir.clone(), 0).await.unwrap();
        let client = reqwest::Client::new();

        let resp = client
            .request(reqwest::Method::OPTIONS, format!("{base_url}/api/v1/agents"))
            .header(header::ORIGIN, "http://tauri.localhost")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
            .header(
                header::ACCESS_CONTROL_REQUEST_HEADERS,
                "authorization, content-type, x-metrodeck-client-version, x-metrodeck-loopback-token",
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let allow_hdrs = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(
            allow_hdrs.contains("x-metrodeck-client-version"),
            "CORS preflight must allow x-metrodeck-client-version, got: {allow_hdrs}"
        );
        assert!(
            allow_hdrs.contains("x-metrodeck-loopback-token"),
            "CORS preflight must allow x-metrodeck-loopback-token, got: {allow_hdrs}"
        );

        let evil_resp = client
            .request(reqwest::Method::OPTIONS, format!("{base_url}/api/v1/agents"))
            .header(header::ORIGIN, "https://evil.example.com")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
            .send()
            .await
            .unwrap();
        assert_eq!(evil_resp.status(), StatusCode::FORBIDDEN);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn discover_peers_records_live_version_and_overlays_managed_infras() {
        let dir = std::env::temp_dir().join(format!("mdt-emb-ver-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = EmbeddedCoreState::open(&dir);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_url = format!("http://{}", listener.local_addr().unwrap());
        let peer_app = Router::new().route(
            "/healthz",
            get(|| async {
                Json(json!({
                    "ok": true,
                    "instance_id": "homelab-live-ver",
                    "version": "0.3.14",
                    "auth_mode": "oidc",
                    "auth_required": true
                }))
            }),
        );
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, peer_app).await;
        });

        {
            let mut g = state.inner.lock().unwrap();
            g.managed_infras.push(json!({
                "id": "homelab-5ee2ef81",
                "name": "homelab",
                "version": "0.3.11",
                "health": "offline",
                "auth_mode": "oidc",
                "endpoint": peer_url,
            }));
        }

        let peers = state.discover_peers().await;
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].version.as_deref(), Some("0.3.14"));

        let Json(list_resp) = handle_list_managed_infras(State(state)).await.unwrap();
        let inf = &list_resp["infras"][0];
        assert_eq!(inf["version"].as_str(), Some("0.3.14"));
        assert_eq!(inf["health"].as_str(), Some("healthy"));

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_peer_bearer_token_isolates_oidc_from_non_oidc_peers() {
        let mk = |auth_mode: PeerAuthMode, auth_token: Option<&str>| ResolvedPeer {
            infra_id: "p1".into(),
            infra_name: "Peer".into(),
            base_url: "https://peer.example.com".into(),
            auth_token: auth_token.map(String::from),
            auth_mode,
            version: None,
        };
        let oidc = Some("global-oidc-jwt");

        // Non-bearer-safe transport never sends any token
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::Oidc, Some("peer-tok")), oidc, false),
            None
        );
        // Disabled peer never receives OIDC or peer token
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::Disabled, Some("peer-tok")), oidc, true),
            None
        );
        // PairingToken peer prefers peer.auth_token and NEVER falls back to global OIDC
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::PairingToken, Some("pair-tok")), oidc, true),
            Some("pair-tok")
        );
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::PairingToken, None), oidc, true),
            None
        );
        // Auto peer prefers peer.auth_token over global OIDC, falling back only when absent
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::Auto, Some("pair-tok")), oidc, true),
            Some("pair-tok")
        );
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::Auto, None), oidc, true),
            oidc
        );
        // OIDC peer uses global OIDC token
        assert_eq!(
            select_peer_bearer_token(&mk(PeerAuthMode::Oidc, None), oidc, true),
            oidc
        );
    }

    #[test]
    fn bounded_peer_routes_blocks_cross_peer_poisoning_and_enforces_cap() {
        let peer_a = ResolvedPeer {
            infra_id: "infra-a".into(),
            infra_name: "A".into(),
            base_url: "http://127.0.0.1:8421".into(),
            auth_token: None,
            auth_mode: PeerAuthMode::Auto,
            version: None,
        };
        let peer_b = ResolvedPeer {
            infra_id: "infra-b".into(),
            infra_name: "B".into(),
            base_url: "http://127.0.0.1:8422".into(),
            auth_token: None,
            auth_mode: PeerAuthMode::Auto,
            version: None,
        };
        let mut routes = BoundedPeerRoutes::new(2);
        assert!(routes.upsert_owned("agt-1", peer_a.clone()));
        // Cross-peer overwrite attempt must be rejected
        assert!(!routes.upsert_owned("agt-1", peer_b.clone()));
        assert_eq!(routes.get("agt-1").unwrap().infra_id, "infra-a");
        // Same-peer refresh succeeds
        assert!(routes.upsert_owned("agt-1", peer_a.clone()));
        // Path traversal keys rejected
        assert!(!routes.upsert_owned("../evil", peer_a.clone()));
        // Capacity bound enforced
        assert!(routes.upsert_owned("agt-2", peer_b.clone()));
        assert!(routes.upsert_owned("agt-3", peer_b.clone()));
        assert_eq!(routes.entries.len(), 2);
    }

    #[test]
    fn path_segment_and_attachment_security_helpers_block_traversal_and_unsafe_mimes() {
        for good in ["agt-123", "q_456", "screenshot_01.png", "report.2026-12.pdf"] {
            assert!(is_safe_path_segment(good), "expected safe segment: {good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "a..b",
            "../secret",
            "a/b",
            "a\\b",
            "a?b=1",
            "a#frag",
            "a%2fb",
            "a\nb",
            "a\0b",
        ] {
            assert!(!is_safe_path_segment(bad), "expected rejected segment: {bad}");
        }

        assert_eq!(
            sanitize_attachment_content_type(Some("image/png; charset=binary")),
            "image/png"
        );
        assert_eq!(
            sanitize_attachment_content_type(Some("text/html; charset=utf-8")),
            "application/octet-stream"
        );
        assert_eq!(
            sanitize_attachment_content_type(Some("application/javascript")),
            "application/octet-stream"
        );
        assert_eq!(
            sanitize_attachment_content_type(Some("application/pdf")),
            "application/pdf"
        );
        assert_eq!(
            sanitize_attachment_disposition("photo-1.png"),
            "attachment; filename=\"photo-1.png\""
        );
        assert_eq!(sanitize_attachment_disposition(".."), "attachment");
    }

    #[tokio::test]
    async fn managed_infra_responses_and_events_strip_secret_tokens() {
        let dir = std::env::temp_dir().join(format!("mdt-emb-redact-{}", Uuid::now_v7().simple()));
        let state = EmbeddedCoreState::open(&dir);

        let Json(upserted) = handle_upsert_managed_infra(
            State(state.clone()),
            Json(json!({
                "id": "peer-secret",
                "name": "Secret Peer",
                "endpoint": "https://peer.example.com",
                "auth_mode": "pairing_token",
                "auth_token": "tok-1",
                "token": "tok-2",
                "pairing_token": "tok-3",
                "peer_auth_token": "tok-4",
            })),
        )
        .await
        .unwrap();

        for key in INFRA_SECRET_KEYS {
            assert!(
                upserted["infra"].get(key).is_none(),
                "upsert response leaked {key}"
            );
        }

        // Emitted event must also be redacted
        let events = state.inner.lock().unwrap().events.clone();
        let last_ev = events.last().expect("expected infra.managed_upserted event");
        for key in INFRA_SECRET_KEYS {
            assert!(
                last_ev.payload.get(key).is_none(),
                "infra.managed_upserted event leaked {key}"
            );
        }

        // List response must be redacted too
        let Json(listed) = handle_list_managed_infras(State(state.clone())).await.unwrap();
        for key in INFRA_SECRET_KEYS {
            assert!(
                listed["infras"][0].get(key).is_none(),
                "list_managed_infras leaked {key}"
            );
        }

        // Subsequent metadata-only upsert preserves stored auth_token internally
        let _ = handle_upsert_managed_infra(
            State(state.clone()),
            Json(json!({
                "id": "peer-secret",
                "name": "Secret Peer Renamed",
                "endpoint": "https://peer.example.com",
                "auth_mode": "pairing_token",
            })),
        )
        .await
        .unwrap();
        let stored = state.inner.lock().unwrap().managed_infras[0].clone();
        assert_eq!(stored.get("auth_token").and_then(Value::as_str), Some("tok-1"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
