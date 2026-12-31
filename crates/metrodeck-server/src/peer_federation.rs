//! Cross-Daemon Peer Session Federation.
//!
//! Allows any `ae-daemon` (e.g. your Windows PC local daemon) to seamlessly discover, list,
//! spawn, prompt, capture tmux, stream transcripts, and shut down live agent sessions running
//! on peer `ae-daemon` nodes registered in `managed_infras` (e.g. `Homelab Daemon` on LAN or
//! Tailscale MagicDNS).
//!
//! Safety guarantees:
//! - Self-loop prevention via per-process `daemon_instance_id()` returned in `/health`.
//! - `?local_only=1` query parameter prevents recursive peer-to-peer fanout.
//! - Fast 800ms health probe cache (15s TTL) + 1.5s list timeout so offline peers never block UI.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};


use metrodeck_protocol::{
    AgentSessionSpec, ApprovalItem, ClawtreeSession, HealthState, InfraAuthMode,
    ManagedInfraSpec, SpawnAgentRequest,
};
use serde_json::{json, Value};

use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct PeerDaemon {
    pub infra_id: String,
    pub infra_name: String,
    pub base_url: String,
    pub hosts: Vec<String>,
    pub auth_mode: InfraAuthMode,
    pub configured_auth_mode: InfraAuthMode,
    pub oidc_issuer: Option<String>,
}

pub(crate) const MAX_PEER_TICKET_JSON_BYTES: usize = 64 * 1024;
pub(crate) const MAX_PEER_INFO_JSON_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_PEER_LIST_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Security (FED-R8-H2): Read an HTTP response body with a strict upper bound (`max_bytes`)
/// and deserialize JSON, preventing OOM from unbounded `resp.json().await` calls.
pub(crate) async fn read_bounded_json<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let bytes = crate::net_security::read_bounded_response_bytes(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid JSON response: {e}"))
}

// Route security lives in `crate::net_routes`, the single networking policy. These wrappers keep
// the long-standing names used across Core.

/// Credential transport check without DNS (see [`crate::net_routes::assess_sync`]).
pub(crate) fn is_secure_oidc_peer_url_sync(raw: &str) -> bool {
    crate::net_routes::credential_safe_sync(raw)
}

pub(crate) use crate::net_routes::CredentialTransport as ValidatedOidcTransport;

/// The verified transport for sending an OIDC ID token to `raw`, or `None`.
pub(crate) async fn resolve_secure_oidc_peer_transport(raw: &str) -> Option<ValidatedOidcTransport> {
    crate::net_routes::credential_transport(raw).await
}

pub(crate) fn build_pinned_oidc_client(
    transport: &ValidatedOidcTransport,
    timeout: Duration,
) -> Option<reqwest::Client> {
    crate::net_routes::pinned_client(transport, timeout)
}

/// Whether an OIDC ID token may be sent to `raw`: HTTPS, loopback, or a connected mesh VPN that
/// actually routes the address (see `crate::net_routes`).
pub(crate) async fn is_secure_oidc_peer_transport(raw: &str) -> bool {
    resolve_secure_oidc_peer_transport(raw).await.is_some()
}

#[derive(Debug, Clone)]
struct CachedPeerEntry {
    checked_at: Instant,
    peer: Option<PeerDaemon>,
    consecutive_failures: u32,
    probing: bool,
}

static INSTANCE_ID: OnceLock<String> = OnceLock::new();
static PEER_CACHE: OnceLock<Mutex<HashMap<String, CachedPeerEntry>>> = OnceLock::new();
static PEER_REPORTED_VERSIONS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static REMOTE_SESSION_ROUTES: OnceLock<Mutex<HashMap<String, PeerDaemon>>> = OnceLock::new();
static REMOTE_APPROVAL_ROUTES: OnceLock<Mutex<HashMap<String, PeerDaemon>>> = OnceLock::new();

fn peer_reported_versions() -> &'static Mutex<HashMap<String, String>> {
    PEER_REPORTED_VERSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_peer_reported_version(infra_id: &str, version: &str) {
    let clean = version.trim();
    if clean.is_empty() {
        return;
    }
    let mut guard = peer_reported_versions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(infra_id.to_string(), clean.to_string());
}

fn get_peer_reported_version(infra_id: &str) -> Option<String> {
    let guard = peer_reported_versions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.get(infra_id).cloned()
}

pub fn daemon_instance_id() -> &'static str {
    INSTANCE_ID
        .get_or_init(|| uuid::Uuid::now_v7().to_string())
        .as_str()
}

fn peer_cache() -> &'static Mutex<HashMap<String, CachedPeerEntry>> {
    PEER_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear all cached peer discovery entries and reset offline backoff timers.
pub fn invalidate_peer_cache() {
    let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.clear();
}

/// Clear cached peer discovery entries for a single `infra_id` so the next probe runs immediately.
pub(crate) fn invalidate_peer_cache_for_infra(infra_id: &str) {
    let prefix = format!("{infra_id}|");
    let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|k, _| !k.starts_with(&prefix));
}

/// Snapshot of live peer health (`Some(true)` online, `Some(false)` offline, `None` not yet probed)
/// and the latest daemon version reported by the peer's `/health` endpoint.
pub(crate) fn live_peer_cache_snapshot(infra_id: &str) -> (Option<bool>, Option<String>) {
    let prefix = format!("{infra_id}|");
    let live_online = {
        let cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
        // Several entries can share the prefix when the infra's endpoint list changed (each list
        // is its own cache key). Use the most recently checked one: picking the first in hash-map
        // order could report a leftover failure for a peer that is answering right now.
        cache
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix))
            .max_by_key(|(_, entry)| entry.checked_at)
            .and_then(|(_, entry)| {
                if entry.peer.is_some() {
                    Some(true)
                } else if entry.consecutive_failures > 0 {
                    Some(false)
                } else {
                    None
                }
            })
    };
    let live_version = get_peer_reported_version(infra_id);
    (live_online, live_version)
}

fn offline_peer_backoff(consecutive_failures: u32) -> Duration {
    match consecutive_failures {
        0 | 1 => Duration::from_secs(4),
        2 => Duration::from_secs(10),
        3 => Duration::from_secs(30),
        _ => Duration::from_secs(60),
    }
}

fn sync_peer_probe_result_to_store(
    state: &AppState,
    infra_id: &str,
    prev_online: Option<bool>,
    now_online: bool,
    reported_version: Option<&str>,
) {
    let Ok(mut spec) = state.store.get_managed_infra(infra_id) else {
        return;
    };
    let clean_ver = reported_version
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let now = chrono::Utc::now();

    if now_online {
        let version_changed = clean_ver.is_some() && spec.version.as_deref() != clean_ver;
        let was_not_healthy = spec.health != HealthState::Healthy;
        let reconnected = prev_online != Some(true);
        let mut cleared_updating = false;
        if crate::updater::is_active_update_state(
            spec.metadata.get("update_state").map(String::as_str),
        ) {
            let elapsed_secs = spec
                .metadata
                .get("update_started_at")
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .map(|dt| (now - dt.with_timezone(&chrono::Utc)).num_seconds())
                .unwrap_or(999);
            // Do not prematurely wipe `update_state` while the peer is still continuously online
            // on its old version (e.g. downloading/verifying a release tarball). Clear once it
            // comes back on a new version, reconnects after a restart drop, or passes the 180s TTL.
            if version_changed || prev_online == Some(false) || elapsed_secs >= 180 {
                spec.metadata.remove("update_state");
                spec.metadata.remove("update_started_at");
                spec.metadata.remove("update_message");
                spec.metadata.remove("update_target_version");
                cleared_updating = true;
            }
        }
        if version_changed || was_not_healthy || cleared_updating || reconnected {
            if let Some(v) = clean_ver {
                spec.version = Some(v.to_string());
            }
            spec.health = HealthState::Healthy;
            spec.last_seen_at = Some(now);
            spec.updated_at = now;
            let _ = state.store.update_managed_infra_if_exists(spec.clone());
        }
        if reconnected || version_changed || was_not_healthy || cleared_updating {
            crate::vm_terminal::invalidate_peer_terminals_cache_for_db(&state.config.db_path);
            let _ = state.store.append_event(
                "infra.health_changed",
                Some(spec.id.clone()),
                None,
                json!({
                    "infra_id": spec.id,
                    "name": spec.name,
                    "health": "healthy",
                    "version": spec.version,
                    "peer_reconnected": reconnected,
                    "update_state": spec.metadata.get("update_state"),
                    "update_started_at": spec.metadata.get("update_started_at"),
                }),
            );
        }
    } else if prev_online == Some(true) || spec.health == HealthState::Healthy {
        spec.health = HealthState::Offline;
        if crate::updater::is_active_update_state(
            spec.metadata.get("update_state").map(String::as_str),
        ) {
            let elapsed_secs = spec
                .metadata
                .get("update_started_at")
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .map(|dt| (now - dt.with_timezone(&chrono::Utc)).num_seconds())
                .unwrap_or(999);
            if elapsed_secs >= 180 {
                spec.metadata.remove("update_state");
                spec.metadata.remove("update_started_at");
                spec.metadata.remove("update_message");
                spec.metadata.remove("update_target_version");
            } else {
                spec.metadata
                    .insert("update_state".into(), "restarting".into());
            }
        }
        spec.updated_at = now;
        let _ = state.store.update_managed_infra_if_exists(spec.clone());
        let _ = state.store.append_event(
            "infra.health_changed",
            Some(spec.id.clone()),
            None,
            json!({
                "infra_id": spec.id,
                "name": spec.name,
                "health": "offline",
                "version": spec.version,
                "peer_reconnected": false,
                "update_state": spec.metadata.get("update_state"),
                "update_started_at": spec.metadata.get("update_started_at"),
            }),
        );
    }
}

fn peer_discovery_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn shared_peer_lan_client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| crate::net_security::build_lan_http_client(Duration::from_secs(15), false))
        .clone()
}

fn shared_peer_long_client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| crate::net_security::build_lan_http_client(Duration::from_secs(60), false))
        .clone()
}

fn shared_peer_get_client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| crate::net_security::build_lan_http_client(Duration::from_secs(15), false))
        .clone()
}

fn shared_peer_probe_client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| crate::net_security::build_lan_http_client(Duration::from_millis(3000), false))
        .clone()
}

fn shared_peer_fast_client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| crate::net_security::build_lan_http_client(Duration::from_millis(2500), false))
        .clone()
}

/// Inspect a JWT's unverified `exp` claim to proactively refresh expiring OIDC tokens before
/// peer calls start returning `401 Unauthorized` and starving federated session caches.
pub(crate) fn jwt_expires_within_secs(token: &str, margin_secs: i64) -> bool {
    use base64::Engine as _;
    let mut parts = token.split('.');
    let _header = parts.next();
    let Some(payload_b64) = parts.next() else {
        return false;
    };
    let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload_b64) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(exp) = val.get("exp").and_then(|v| v.as_i64()) else {
        return false;
    };
    exp <= chrono::Utc::now().timestamp() + margin_secs
}

fn session_routes() -> &'static Mutex<HashMap<String, PeerDaemon>> {
    REMOTE_SESSION_ROUTES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_valid_peer_returned_id(id: &str) -> bool {
    crate::net_security::validate_url_path_segment("peer_id", id).is_ok()
}

pub fn record_remote_session_route(agent_id: &str, peer: &PeerDaemon) {
    if !is_valid_peer_returned_id(agent_id) {
        return;
    }
    let mut guard = session_routes().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(agent_id) {
        if existing.infra_id != peer.infra_id {
            return;
        }
    }
    guard.insert(agent_id.to_string(), peer.clone());
}

fn record_remote_session_route_checked(state: &AppState, agent_id: &str, peer: &PeerDaemon) -> bool {
    if !is_valid_peer_returned_id(agent_id) {
        return false;
    }
    if state.store.get_agent_session(agent_id).is_ok() {
        return false;
    }
    let mut guard = session_routes().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(agent_id) {
        if existing.infra_id != peer.infra_id {
            // Allow updating a stale route if the previous infra_id was consolidated/deleted
            // (so sessions are never silently hidden until daemon restart).
            if state.store.get_managed_infra(&existing.infra_id).is_ok() {
                return false;
            }
        }
    }
    guard.insert(agent_id.to_string(), peer.clone());
    true
}

pub fn forget_remote_session_route(agent_id: &str) {
    let mut guard = session_routes().lock().unwrap_or_else(|e| e.into_inner());
    guard.remove(agent_id);
}

/// Security (FED-R8-H1): Only forget a remote session route if it is owned by `peer_infra_id`,
/// preventing a compromised or stale peer from evicting another peer's active session route.
pub fn forget_remote_session_route_for_peer(agent_id: &str, peer_infra_id: &str) -> bool {
    let mut guard = session_routes().lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .get(agent_id)
        .is_some_and(|existing| existing.infra_id == peer_infra_id)
    {
        guard.remove(agent_id);
        return true;
    }
    false
}

pub fn cached_remote_session_route(agent_id: &str) -> Option<PeerDaemon> {
    let guard = session_routes().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(agent_id).cloned()
}

fn approval_routes() -> &'static Mutex<HashMap<String, PeerDaemon>> {
    REMOTE_APPROVAL_ROUTES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn record_remote_approval_route(approval_id: &str, peer: &PeerDaemon) {
    if !is_valid_peer_returned_id(approval_id) {
        return;
    }
    let mut guard = approval_routes().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(approval_id) {
        if existing.infra_id != peer.infra_id {
            return;
        }
    }
    guard.insert(approval_id.to_string(), peer.clone());
}

fn record_remote_approval_route_checked(
    state: &AppState,
    approval_id: &str,
    peer: &PeerDaemon,
) -> bool {
    if !is_valid_peer_returned_id(approval_id) {
        return false;
    }
    if state.store.get_approval(approval_id).is_ok() {
        return false;
    }
    let mut guard = approval_routes().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(approval_id) {
        if existing.infra_id != peer.infra_id {
            return false;
        }
    }
    guard.insert(approval_id.to_string(), peer.clone());
    true
}

pub fn cached_remote_approval_route(approval_id: &str) -> Option<PeerDaemon> {
    let guard = approval_routes().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(approval_id).cloned()
}

fn extract_host(url: &str) -> Option<String> {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))?;
    let host_port = stripped.split('/').next()?;
    let host = if host_port.starts_with('[') {
        host_port.split(']').next()?.trim_start_matches('[')
    } else {
        host_port.split(':').next()?
    };
    let clean = host.trim().to_ascii_lowercase();
    if clean.is_empty() || clean == "127.0.0.1" || clean == "localhost" {
        return None;
    }
    Some(clean)
}

fn collect_daemon_candidate_urls(infra: &ManagedInfraSpec) -> Vec<String> {
    let mut cands: Vec<(u16, String)> = Vec::new();

    // 1. Explicit Core Daemon endpoints stored on a unified Managed Infra node
    //    (e.g. `homelab` runs `ae-infra` on :8430 and `ae-daemon` on :8420).
    if let Some(raw_list) = infra.metadata.get("daemon_endpoints") {
        for (idx, part) in raw_list.split([',', ';', '\n']).enumerate() {
            let u = part.trim().trim_end_matches('/').to_string();
            if u.is_empty() || u.contains("127.0.0.1") || u.contains("localhost") {
                continue;
            }
            cands.push((idx as u16, u));
        }
    }
    if let Some(raw_single) = infra.metadata.get("daemon_endpoint") {
        let u = raw_single.trim().trim_end_matches('/').to_string();
        if !u.is_empty() && !u.contains("127.0.0.1") && !u.contains("localhost") {
            cands.push((5, u));
        }
    }

    // 2. Fallback: standalone Core Daemon infra specs whose primary endpoints point directly at :8420.
    for ep in &infra.endpoints {
        let u = ep.url.trim().trim_end_matches('/').to_string();
        if u.is_empty()
            || u.contains("127.0.0.1")
            || u.contains("localhost")
            || crate::infra_registry::is_likely_virtual_bridge_url(&u)
        {
            continue;
        }
        cands.push((20 + ep.priority as u16, u));
    }
    let primary = infra.endpoint.trim().trim_end_matches('/').to_string();
    if !primary.is_empty()
        && !primary.contains("127.0.0.1")
        && !primary.contains("localhost")
        && !crate::infra_registry::is_likely_virtual_bridge_url(&primary)
        && !cands.iter().any(|(_, u)| u == &primary)
    {
        cands.push((35, primary));
    }
    cands.sort_by_key(|(prio, _)| *prio);
    let mut seen = HashSet::new();
    cands
        .into_iter()
        .filter(|(_, u)| seen.insert(u.clone()))
        .map(|(_, u)| u)
        .collect()
}

fn collect_hosts(infra: &ManagedInfraSpec) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut seen = HashSet::new();
    for u in collect_daemon_candidate_urls(infra) {
        if let Some(h) = extract_host(&u) {
            if seen.insert(h.clone()) {
                hosts.push(h);
            }
        }
    }
    hosts
}

fn parse_auth_mode_str(raw: &str) -> Option<InfraAuthMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "disabled" | "none" | "off" => Some(InfraAuthMode::Disabled),
        "pairing_token" | "pairing" | "token" => Some(InfraAuthMode::PairingToken),
        "oidc" | "google" | "jwt" => Some(InfraAuthMode::Oidc),
        _ => None,
    }
}

/// Picks the endpoint to use among reachable ones (`(priority index, url, auth, secure)`).
/// With OIDC, an address the ID token may be sent to wins over a closer one it may not (e.g.
/// Tailscale over plain-`http` LAN), so the peer stays reachable instead of being refused.
fn pick_peer_endpoint(
    mut reachable: Vec<(usize, String, InfraAuthMode, bool)>,
    configured: InfraAuthMode,
) -> Option<(String, InfraAuthMode)> {
    let needs_secure = configured == InfraAuthMode::Oidc;
    // The app opens terminal WebSockets straight to this URL, so after credential safety prefer an
    // address its web view can open over plaintext (a MagicDNS name rather than a mesh IP, which
    // macOS ATS blocks; see `net_routes::webview_blocks_plaintext`).
    reachable.sort_by_key(|(idx, url, _, secure)| {
        (needs_secure && !*secure, crate::net_routes::webview_blocks_plaintext(url), *idx)
    });
    reachable.into_iter().next().map(|(_, url, auth, _)| (url, auth))
}

async fn probe_peer_daemon(my_instance_id: &str, infra: &ManagedInfraSpec) -> Option<PeerDaemon> {
    use futures_util::stream::{FuturesUnordered, StreamExt};

    let urls = collect_daemon_candidate_urls(infra);
    if urls.is_empty() {
        return None;
    }
    let client = shared_peer_probe_client().ok()?;
    let my_id = my_instance_id.to_string();
    let hosts = collect_hosts(infra);
    let fallback_auth = crate::infra_registry::effective_infra_auth_mode(infra);

    // Probe all candidate URLs in parallel with early-exit racing: return immediately once the
    // best-priority usable candidate responds (or after a short 220ms grace window once any
    // candidate responds) so unreachable/firewalled IPs never stall discovery for 1,500ms.
    let mut pending: FuturesUnordered<_> = urls
        .into_iter()
        .enumerate()
        .map(|(idx, url)| {
            let client = client.clone();
            let my_id = my_id.clone();
            async move {
                // Security (SRV-R6-H1): Pre-validate candidate URL before sending any HTTP request
                // so literal metadata IPs (169.254.169.254, [fd00:ec2::254], 100.100.100.200) are blocked.
                if crate::extensions::validate_outbound_http_url(&url, &[]).is_err() {
                    return None;
                }
                let health_url = format!("{url}/health");
                let resp = client.get(&health_url).send().await.ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                let body: Value = read_bounded_json(resp, MAX_PEER_INFO_JSON_BYTES).await.ok()?;
                let is_core_daemon =
                    body.get("service").and_then(Value::as_str) == Some("metrodeck");
                if !is_core_daemon {
                    // Standalone ae-infra (:8430) — skip, do not fail the whole node.
                    return None;
                }
                if body.get("instance_id").and_then(Value::as_str) == Some(my_id.as_str()) {
                    // Self-loop guard: never federate with our own process.
                    return None;
                }
                let reported_version = body
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                if let Some(ref rv) = reported_version {
                    record_peer_reported_version(&infra.id, rv);
                }
                let reported_auth = body
                    .get("auth_mode")
                    .and_then(Value::as_str)
                    .and_then(parse_auth_mode_str);
                let secure = is_secure_oidc_peer_transport(&url).await;
                // Never allow an unauthenticated `/health` response to upgrade a peer to OIDC auth
                // (which would leak Google/OIDC ID tokens to an untrusted or plaintext endpoint).
                let auth_mode = match reported_auth {
                    Some(InfraAuthMode::Oidc) if fallback_auth == InfraAuthMode::Oidc && secure =>
                    {
                        InfraAuthMode::Oidc
                    }
                    Some(InfraAuthMode::Oidc) => fallback_auth,
                    Some(other) => other,
                    None => fallback_auth,
                };
                Some((idx, url, auth_mode, secure))
            }
        })
        .collect();

    let needs_secure = fallback_auth == InfraAuthMode::Oidc;
    let mut winners: Vec<(usize, String, InfraAuthMode, bool)> = Vec::new();
    let mut grace_deadline: Option<tokio::time::Instant> = None;

    loop {
        let next_item = if let Some(deadline) = grace_deadline {
            match tokio::time::timeout_at(deadline, pending.next()).await {
                Ok(item) => item,
                Err(_) => break,
            }
        } else {
            pending.next().await
        };
        let Some(maybe_win) = next_item else {
            break;
        };
        if let Some(win) = maybe_win {
            let is_secure = win.3;
            let is_preferred = (!needs_secure || is_secure)
                && !crate::net_routes::webview_blocks_plaintext(&win.1);
            let is_top_priority = win.0 == 0 && is_preferred;
            winners.push(win);
            if is_top_priority {
                break;
            }
            // For OIDC peers, only arm the short grace cutoff once a *secure* candidate has
            // responded — never let a 2ms plaintext LAN `/health` reply cut off a 400ms Tailscale
            // reply and poison PEER_CACHE with an unusable LAN URL for 45s.
            if (!needs_secure || is_secure) && grace_deadline.is_none() {
                let grace_ms = if is_preferred { 180 } else { 350 };
                grace_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(grace_ms));
            }
        }
    }

    let (base_url, auth_mode) = pick_peer_endpoint(winners, fallback_auth)?;
    crate::infra_registry::remember_resolved_infra_endpoint(&infra.id, &base_url);
    let oidc_issuer = infra
        .oidc
        .as_ref()
        .map(|o| o.issuer_url.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if fallback_auth == InfraAuthMode::Oidc {
                Some("https://accounts.google.com".to_string())
            } else {
                None
            }
        });
    Some(PeerDaemon {
        infra_id: infra.id.clone(),
        infra_name: infra.name.clone(),
        base_url,
        hosts,
        auth_mode,
        configured_auth_mode: fallback_auth,
        oidc_issuer,
    })
}

async fn resolve_peer_auth_token_with_verified_transport(
    state: &AppState,
    peer: &PeerDaemon,
    force_refresh: bool,
    transport_verified: bool,
) -> Option<String> {
    match peer.auth_mode {
        InfraAuthMode::Disabled => None,
        InfraAuthMode::PairingToken => {
            crate::infra_registry::load_infra_token(state, &peer.infra_id)
        }
        InfraAuthMode::Oidc => {
            if peer.configured_auth_mode != InfraAuthMode::Oidc || !transport_verified {
                tracing::warn!(
                    infra_id = %peer.infra_id,
                    base_url = %peer.base_url,
                    "Refusing to send OIDC ID token to peer without explicit OIDC config over HTTPS/loopback/Tailscale"
                );
                return None;
            }
            // Security (FED-R8-M1): Strictly scope fallback JWT lookups to this peer's
            // configured OIDC issuer (defaulting to Google) so cross-issuer JWTs are never leaked.
            let expected_issuer = peer
                .oidc_issuer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(Some("https://accounts.google.com"));
            if force_refresh {
                let _ = tokio::time::timeout(
                    Duration::from_secs(4),
                    crate::account_sync::load_fresh_google_drive_token(state, true),
                )
                .await;
                if let Some(tok) = crate::account_sync::load_oidc_id_token(state) {
                    if !jwt_expires_within_secs(&tok, 10) {
                        return Some(tok);
                    }
                }
                if let Some(live) = crate::auth::latest_verified_oidc_jwt(expected_issuer) {
                    return Some(live);
                }
                if let Some(tok) = crate::account_sync::load_oidc_id_token(state) {
                    return Some(tok);
                }
                return crate::infra_registry::load_infra_token(state, &peer.infra_id);
            }

            if let Some(tok) = crate::account_sync::load_oidc_id_token(state) {
                if !jwt_expires_within_secs(&tok, 120) {
                    return Some(tok);
                }
                if !jwt_expires_within_secs(&tok, 10) {
                    // Expiring within 120s but still valid: return immediately and refresh in background.
                    let st = state.clone();
                    tokio::spawn(async move {
                        let _ = crate::account_sync::load_fresh_google_drive_token(&st, true).await;
                    });
                    return Some(tok);
                }
                // Vault token is already expired: prefer live verified OIDC JWT before blocking.
                if let Some(live) = crate::auth::latest_verified_oidc_jwt(expected_issuer) {
                    let st = state.clone();
                    tokio::spawn(async move {
                        let _ = crate::account_sync::load_fresh_google_drive_token(&st, true).await;
                    });
                    return Some(live);
                }
                let _ = tokio::time::timeout(
                    Duration::from_secs(4),
                    crate::account_sync::load_fresh_google_drive_token(state, true),
                )
                .await;
                if let Some(fresh) = crate::account_sync::load_oidc_id_token(state) {
                    return Some(fresh);
                }
                return Some(tok);
            }

            // No vault id_token yet: check in-memory verified OIDC JWT first as valid fallback.
            if let Some(live) = crate::auth::latest_verified_oidc_jwt(expected_issuer) {
                return Some(live);
            }

            // Trigger a bounded (4s) synchronous refresh from the stored Google refresh token.
            let _ = tokio::time::timeout(
                Duration::from_secs(4),
                crate::account_sync::load_fresh_google_drive_token(state, true),
            )
            .await;
            if let Some(tok) = crate::account_sync::load_oidc_id_token(state) {
                return Some(tok);
            }
            if let Some(live) = crate::auth::latest_verified_oidc_jwt(expected_issuer) {
                return Some(live);
            }
            crate::infra_registry::load_infra_token(state, &peer.infra_id)
        }
    }
}

/// Resolve the bearer credential required to call a peer `ae-daemon` (supports OIDC with automatic
/// Google ID token refresh, and PairingToken fallback).
pub async fn resolve_peer_auth_token(
    state: &AppState,
    peer: &PeerDaemon,
    force_refresh: bool,
) -> Option<String> {
    let transport_verified = if peer.auth_mode == InfraAuthMode::Oidc {
        peer.configured_auth_mode == InfraAuthMode::Oidc
            && is_secure_oidc_peer_transport(&peer.base_url).await
    } else {
        true
    };
    resolve_peer_auth_token_with_verified_transport(state, peer, force_refresh, transport_verified)
        .await
}

/// Send an authenticated request to a peer `ae-daemon`, automatically refreshing the OIDC ID token
/// once if the peer rejects an expired token with `401 Unauthorized`.
///
/// Security (SRV-R6-M1): Resolves `ValidatedOidcTransport` ONCE for OIDC peers. If transport
/// validation or pinned mesh client construction fails, FAILS CLOSED (returns an error;
/// never falls back to the unpinned client and never performs a second DNS lookup).
async fn send_peer_request_with_timeout(
    state: &AppState,
    peer: &PeerDaemon,
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    crate::extensions::validate_outbound_http_url(url, &[])
        .map_err(|e| format!("blocked peer request URL: {e}"))?;

    let (pinned_client, transport_verified) = if peer.auth_mode == InfraAuthMode::Oidc {
        if peer.configured_auth_mode != InfraAuthMode::Oidc {
            return Err(format!(
                "refusing OIDC peer request to '{}' without explicit OIDC configuration",
                peer.infra_name
            ));
        }
        let Some(tr) = resolve_secure_oidc_peer_transport(url).await else {
            return Err(format!(
                "refusing OIDC peer request to '{}' over insecure/unverified transport",
                peer.infra_name
            ));
        };
        let pinned = match &tr {
            ValidatedOidcTransport::HttpsOrLoopback => None,
            ValidatedOidcTransport::PinnedMesh { .. } => {
                let Some(built) = build_pinned_oidc_client(&tr, timeout) else {
                    return Err(format!(
                        "failed to build pinned mesh HTTP client for peer '{}'",
                        peer.infra_name
                    ));
                };
                Some(built)
            }
        };
        (pinned, true)
    } else {
        (None, true)
    };

    let effective_client = pinned_client.as_ref().unwrap_or(client);
    let mut token =
        resolve_peer_auth_token_with_verified_transport(state, peer, false, transport_verified)
            .await;
    for attempt in 0..2 {
        let mut req = effective_client.request(method.clone(), url).timeout(timeout);
        if let Some(target_ver) = crate::updater::effective_fleet_target_version() {
            req = req.header(crate::updater::CLIENT_VERSION_HEADER, target_ver.to_string());
        }
        if let Some(ref tok) = token {
            req = req.bearer_auth(tok);
        }
        if let Some(body) = payload {
            req = req.json(body);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && attempt == 0
            && peer.auth_mode == InfraAuthMode::Oidc
        {
            if let Some(fresh) = resolve_peer_auth_token_with_verified_transport(
                state,
                peer,
                true,
                transport_verified,
            )
            .await
            {
                if token.as_deref() != Some(fresh.as_str()) {
                    token = Some(fresh);
                    continue;
                }
            }
        }
        return Ok(resp);
    }
    unreachable!()
}

#[allow(dead_code)]
async fn send_peer_request(
    state: &AppState,
    peer: &PeerDaemon,
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    payload: Option<&Value>,
) -> Result<reqwest::Response, String> {
    send_peer_request_with_timeout(
        state,
        peer,
        client,
        method,
        url,
        payload,
        Duration::from_secs(15),
    )
    .await
}

/// Discover all currently reachable peer `ae-daemon` nodes from `managed_infras` (45s positive /
/// exponential 25s -> 60s -> 120s negative cached, per-infra non-blocking SWR refresh).
const PEER_PROBE_POSITIVE_TTL: Duration = Duration::from_secs(45);
const FEDERATED_SWR_FRESH: Duration = Duration::from_secs(5);
const FEDERATED_SWR_STALE: Duration = Duration::from_secs(60);

struct PeerProbeGuard {
    key: String,
    committed: bool,
}

impl PeerProbeGuard {
    fn new(key: String) -> Self {
        Self {
            key,
            committed: false,
        }
    }

    fn commit(mut self, peer: Option<PeerDaemon>) -> (Option<bool>, bool) {
        let checked_at = Instant::now();
        let now_online = peer.is_some();
        let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
        let prev_online = cache.get(&self.key).and_then(|prev| {
            if prev.peer.is_some() {
                Some(true)
            } else if prev.consecutive_failures > 0 {
                Some(false)
            } else {
                None
            }
        });
        let consecutive_failures = if now_online {
            0
        } else {
            cache
                .get(&self.key)
                .map(|prev| prev.consecutive_failures.saturating_add(1))
                .unwrap_or(1)
        };
        cache.insert(
            self.key.clone(),
            CachedPeerEntry {
                checked_at,
                peer,
                consecutive_failures,
                probing: false,
            },
        );
        self.committed = true;
        (prev_online, now_online)
    }
}

impl Drop for PeerProbeGuard {
    fn drop(&mut self) {
        if !self.committed {
            let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get_mut(&self.key) {
                entry.probing = false;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwrDecision {
    ServeCached,
    ServeCachedAndRefresh,
    FetchSync,
}

pub(crate) fn decide_swr(
    last_fetched: Option<Instant>,
    in_flight: bool,
    now: Instant,
    fresh_ttl: Duration,
    stale_ttl: Duration,
) -> SwrDecision {
    let Some(at) = last_fetched else {
        return SwrDecision::FetchSync;
    };
    let age = now.saturating_duration_since(at);
    if age < fresh_ttl {
        SwrDecision::ServeCached
    } else if age < stale_ttl {
        if in_flight {
            SwrDecision::ServeCached
        } else {
            SwrDecision::ServeCachedAndRefresh
        }
    } else {
        SwrDecision::FetchSync
    }
}

fn infra_probe_cache_key(inf: &ManagedInfraSpec) -> String {
    let mut urls: Vec<&str> = Vec::with_capacity(1 + inf.endpoints.len());
    urls.push(inf.endpoint.trim());
    for ep in &inf.endpoints {
        urls.push(ep.url.trim());
    }
    format!("{}|{}", inf.id, urls.join(","))
}

fn peer_scope_key(state: &AppState) -> (String, HashSet<String>) {
    let infras = state.store.list_managed_infras().unwrap_or_default();
    let mut known_infras = HashSet::with_capacity(infras.len());
    let mut peer_keys: Vec<String> = Vec::new();
    for inf in infras {
        known_infras.insert(inf.id.clone());
        if !crate::infra_registry::is_self_machine_infra(state, &inf) {
            peer_keys.push(infra_probe_cache_key(&inf));
        }
    }
    peer_keys.sort();
    (peer_keys.join(";"), known_infras)
}

pub async fn discover_peer_daemons(state: &AppState) -> Vec<PeerDaemon> {
    // Evaluate `is_self_machine_infra` (which reads SQLite) BEFORE locking `PEER_CACHE`
    // so we never hold `PEER_CACHE` across SQLite locks.
    let infras = state.store.list_managed_infras().unwrap_or_default();
    let remote_infras: Vec<(String, ManagedInfraSpec)> = infras
        .into_iter()
        .filter(|inf| !crate::infra_registry::is_self_machine_infra(state, inf))
        .map(|inf| (infra_probe_cache_key(&inf), inf))
        .collect();
    if remote_infras.is_empty() {
        return Vec::new();
    }

    let now = Instant::now();
    let mut active: Vec<PeerDaemon> = Vec::new();
    let mut bg_to_probe: Vec<(String, ManagedInfraSpec, bool)> = Vec::new();
    let mut cold_to_probe: Vec<(String, ManagedInfraSpec)> = Vec::new();

    {
        let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
        // Drop entries left behind when an infra's endpoint list changed (each list is its own key).
        // They are never probed again, so a stale failure would otherwise linger forever.
        let current_keys: HashSet<&str> = remote_infras.iter().map(|(k, _)| k.as_str()).collect();
        let current_ids: HashSet<&str> = remote_infras.iter().map(|(_, inf)| inf.id.as_str()).collect();
        cache.retain(|k, entry| {
            let id = k.split_once('|').map_or(k.as_str(), |(id, _)| id);
            entry.probing || !current_ids.contains(id) || current_keys.contains(k.as_str())
        });
        for (key, inf) in remote_infras {
            if let Some(entry) = cache.get_mut(&key) {
                let was_online = entry.peer.is_some();
                if let Some(ref p) = entry.peer {
                    active.push(p.clone());
                }
                let ttl = if was_online {
                    PEER_PROBE_POSITIVE_TTL
                } else if crate::updater::is_active_update_state(
                    inf.metadata.get("update_state").map(String::as_str),
                ) {
                    offline_peer_backoff(entry.consecutive_failures).min(Duration::from_secs(3))
                } else {
                    offline_peer_backoff(entry.consecutive_failures)
                };
                if now.saturating_duration_since(entry.checked_at) >= ttl && !entry.probing {
                    entry.probing = true;
                    bg_to_probe.push((key, inf, was_online));
                }
            } else {
                cold_to_probe.push((key, inf));
            }
        }
    }

    // Spawn non-blocking background refresh probes for expired cached entries (online or offline).
    if !bg_to_probe.is_empty() {
        let my_instance_id = state.instance_id.clone();
        for (key, inf, was_online) in bg_to_probe {
            let my_id = my_instance_id.clone();
            let bg_state = state.clone();
            tokio::spawn(async move {
                let guard = PeerProbeGuard::new(key);
                let mut peer = probe_peer_daemon(&my_id, &inf).await;
                // Hysteresis for previously-online peers: retry once after a brief pause before
                // flipping offline so a momentary CPU/disk spike on the remote host never drops sessions.
                if peer.is_none() && was_online {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    peer = probe_peer_daemon(&my_id, &inf).await;
                }
                let (prev_online, found_online) = guard.commit(peer);
                let reported = if found_online {
                    get_peer_reported_version(&inf.id)
                } else {
                    None
                };
                sync_peer_probe_result_to_store(
                    &bg_state,
                    &inf.id,
                    prev_online,
                    found_online,
                    reported.as_deref(),
                );
                if found_online {
                    crate::infra_registry::maybe_schedule_peer_fleet_auto_update(
                        &bg_state,
                        &inf,
                        reported.as_deref(),
                    );
                }
            });
        }
    }

    // Per-infra SWR: when every infra has already been probed at least once, return immediately!
    if cold_to_probe.is_empty() {
        return active;
    }

    // True cold-start: serialize through single-flight gate so concurrent cold requests share probes.
    let _gate = peer_discovery_gate().lock().await;
    let mut truly_cold: Vec<(String, ManagedInfraSpec)> = Vec::new();
    {
        let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
        for (key, inf) in cold_to_probe {
            if let Some(entry) = cache.get(&key) {
                if let Some(ref p) = entry.peer {
                    if !active.iter().any(|a| a.infra_id == p.infra_id) {
                        active.push(p.clone());
                    }
                }
            } else {
                // Seed placeholder marked `probing = true` so concurrent callers won't duplicate probes.
                cache.insert(
                    key.clone(),
                    CachedPeerEntry {
                        checked_at: Instant::now(),
                        peer: None,
                        consecutive_failures: 0,
                        probing: true,
                    },
                );
                truly_cold.push((key, inf));
            }
        }
    }

    if !truly_cold.is_empty() {
        let my_instance_id = state.instance_id.clone();
        let total = truly_cold.len();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<PeerDaemon>>(total.max(1));
        for (key, inf) in truly_cold {
            let my_id = my_instance_id.clone();
            let tx = tx.clone();
            let bg_state = state.clone();
            tokio::spawn(async move {
                let guard = PeerProbeGuard::new(key);
                let peer = probe_peer_daemon(&my_id, &inf).await;
                let res = peer.clone();
                let (prev_online, found_online) = guard.commit(peer);
                let reported = if found_online {
                    get_peer_reported_version(&inf.id)
                } else {
                    None
                };
                sync_peer_probe_result_to_store(
                    &bg_state,
                    &inf.id,
                    prev_online,
                    found_online,
                    reported.as_deref(),
                );
                if found_online {
                    crate::infra_registry::maybe_schedule_peer_fleet_auto_update(
                        &bg_state,
                        &inf,
                        reported.as_deref(),
                    );
                }
                let _ = tx.send(res).await;
            });
        }
        drop(tx);

        // Probe peers in parallel without an offline/blackholed peer blocking an online peer:
        // once at least one peer responds online, wait a short 350ms grace window for other fast
        // online peers while slow/offline cold probes finish populating PEER_CACHE in background.
        let mut grace_deadline: Option<tokio::time::Instant> = None;
        let mut received = 0usize;
        while received < total {
            let item = if let Some(deadline) = grace_deadline {
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(v) => v,
                    Err(_) => break,
                }
            } else {
                rx.recv().await
            };
            let Some(maybe_peer) = item else {
                break;
            };
            received += 1;
            if let Some(p) = maybe_peer {
                if !active.iter().any(|a| a.infra_id == p.infra_id) {
                    active.push(p);
                }
                if grace_deadline.is_none() && received < total {
                    grace_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(350));
                }
            }
        }
    }

    active
}

/// Find a reachable peer daemon matching a target `infra_id` — either directly by ID
/// (e.g. `homelab-daemon-01`) or by sharing a host/IP with a companion infra node
/// (e.g. `homelab-node01` on `192.168.1.50` / `node01.tail000000.ts.net`).
pub async fn find_peer_for_target_infra(state: &AppState, target_infra_id: &str) -> Option<PeerDaemon> {
    let peers = discover_peer_daemons(state).await;
    if let Some(exact) = peers.iter().find(|p| p.infra_id == target_infra_id) {
        return Some(exact.clone());
    }
    let target_spec = state.store.get_managed_infra(target_infra_id).ok()?;
    let target_hosts = collect_hosts(&target_spec);
    if target_hosts.is_empty() {
        return None;
    }
    peers
        .into_iter()
        .find(|p| p.hosts.iter().any(|h| target_hosts.contains(h)))
}

/// How long a peer's last-known sessions are still shown after it stops answering. Covers the
/// seconds after waking from sleep (Wi-Fi and Tailscale reconnecting) and brief network blips,
/// so the session list doesn't empty out and stay empty until the next refresh.
const FEDERATED_AGENTS_GRACE: Duration = Duration::from_secs(10 * 60);

type AgentsCache = Mutex<HashMap<String, (Instant, Vec<AgentSessionSpec>)>>;

fn federated_agents_cache() -> &'static AgentsCache {
    static CACHE: OnceLock<AgentsCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Combines this round's answers (per infra) with recent answers from peers that didn't answer
/// this time. Fresh answers replace the cache, so ended sessions disappear as soon as the peer
/// answers again; entries older than `grace` or for infras that no longer exist are dropped.
fn merge_with_last_known<T: Clone>(
    fresh: HashMap<String, Vec<T>>,
    cache: &mut HashMap<String, (Instant, Vec<T>)>,
    now: Instant,
    grace: Duration,
    known_infras: &HashSet<String>,
) -> Vec<T> {
    cache.retain(|id, (at, _)| known_infras.contains(id) && now.saturating_duration_since(*at) < grace);
    let mut out = Vec::new();
    // Peers that didn't answer this round: their last-known sessions, while still recent.
    for (id, (_, list)) in cache.iter() {
        if !fresh.contains_key(id) {
            out.extend(list.iter().cloned());
        }
    }
    for (id, list) in fresh {
        out.extend(list.iter().cloned());
        cache.insert(id, (now, list));
    }
    out
}

struct SwrSlot<T> {
    last_fetched: Instant,
    in_flight: bool,
    items: Vec<T>,
}

/// RAII guard that guarantees `SwrSlot.in_flight` is cleared even if a background refresh task
/// panics or is aborted before calling [`Self::commit`].
struct SwrInFlightGuard<T: 'static> {
    map: &'static Mutex<HashMap<String, SwrSlot<T>>>,
    key: String,
    committed: bool,
}

impl<T: 'static> SwrInFlightGuard<T> {
    fn new(map: &'static Mutex<HashMap<String, SwrSlot<T>>>, key: String) -> Self {
        Self {
            map,
            key,
            committed: false,
        }
    }

    fn commit(mut self, items: Vec<T>) {
        let mut swr = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if swr.len() >= 16 && !swr.contains_key(&self.key) {
            swr.clear();
        }
        swr.insert(
            self.key.clone(),
            SwrSlot {
                last_fetched: Instant::now(),
                in_flight: false,
                items,
            },
        );
        self.committed = true;
    }
}

impl<T: 'static> Drop for SwrInFlightGuard<T> {
    fn drop(&mut self) {
        if !self.committed {
            let mut swr = self.map.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = swr.get_mut(&self.key) {
                slot.in_flight = false;
            }
        }
    }
}

fn federated_agents_swr() -> &'static Mutex<HashMap<String, SwrSlot<AgentSessionSpec>>> {
    static SWR: OnceLock<Mutex<HashMap<String, SwrSlot<AgentSessionSpec>>>> = OnceLock::new();
    SWR.get_or_init(|| Mutex::new(HashMap::new()))
}

fn federated_approvals_swr() -> &'static Mutex<HashMap<String, SwrSlot<ApprovalItem>>> {
    static SWR: OnceLock<Mutex<HashMap<String, SwrSlot<ApprovalItem>>>> = OnceLock::new();
    SWR.get_or_init(|| Mutex::new(HashMap::new()))
}

fn federated_clawtree_swr() -> &'static Mutex<HashMap<String, SwrSlot<ClawtreeSession>>> {
    static SWR: OnceLock<Mutex<HashMap<String, SwrSlot<ClawtreeSession>>>> = OnceLock::new();
    SWR.get_or_init(|| Mutex::new(HashMap::new()))
}

fn federated_projects_swr() -> &'static Mutex<HashMap<String, SwrSlot<metrodeck_protocol::Project>>> {
    static SWR: OnceLock<Mutex<HashMap<String, SwrSlot<metrodeck_protocol::Project>>>> =
        OnceLock::new();
    SWR.get_or_init(|| Mutex::new(HashMap::new()))
}

fn federated_integrations_swr() -> &'static Mutex<HashMap<String, SwrSlot<Value>>> {
    static SWR: OnceLock<Mutex<HashMap<String, SwrSlot<Value>>>> = OnceLock::new();
    SWR.get_or_init(|| Mutex::new(HashMap::new()))
}

type UsagePeerSummaryItem = (String, String, metrodeck_protocol::UsageSummaryResponse);

fn federated_usage_swr() -> &'static Mutex<HashMap<String, SwrSlot<UsagePeerSummaryItem>>> {
    static SWR: OnceLock<Mutex<HashMap<String, SwrSlot<UsagePeerSummaryItem>>>> = OnceLock::new();
    SWR.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Immediately patch all in-memory federated session caches (`federated_agents_swr`,
/// `federated_agents_cache`, `federated_clawtree_swr`) after a proxied `PATCH /api/v1/agents/{id}`
/// succeeds so subsequent `GET /api/v1/agents` calls never serve the pre-rename name from SWR cache.
pub fn update_cached_federated_agent(updated: &AgentSessionSpec) {
    {
        let mut swr = federated_agents_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in swr.values_mut() {
            for item in &mut slot.items {
                if item.entity_id == updated.entity_id {
                    *item = updated.clone();
                }
            }
        }
    }
    {
        let mut cache = federated_agents_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, list) in cache.values_mut() {
            for item in list.iter_mut() {
                if item.entity_id == updated.entity_id {
                    *item = updated.clone();
                }
            }
        }
    }
    {
        let mut ct_swr = federated_clawtree_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in ct_swr.values_mut() {
            for ct in &mut slot.items {
                if ct.entity_id.as_deref() == Some(updated.entity_id.as_str())
                    || updated
                        .clawtree_session
                        .as_deref()
                        .is_some_and(|s| s == ct.name)
                {
                    ct.nickname = Some(updated.name.clone());
                }
            }
        }
    }
}

/// Immediately patch the cached status of a federated agent across all in-memory caches after a
/// proxied mutation (e.g. crash recovery) succeeds so `GET /api/v1/agents` does not serve stale
/// `degraded`/`error` state during the SWR window.
pub fn update_cached_federated_agent_status(
    agent_id: &str,
    status: metrodeck_protocol::EntityStatus,
) {
    let ct_status = match status {
        metrodeck_protocol::EntityStatus::Working
        | metrodeck_protocol::EntityStatus::Provisioning => {
            metrodeck_protocol::ClawtreeStatus::Working
        }
        metrodeck_protocol::EntityStatus::WaitingOnSubagents => {
            metrodeck_protocol::ClawtreeStatus::WaitingOnSubagents
        }
        metrodeck_protocol::EntityStatus::NeedsInput
        | metrodeck_protocol::EntityStatus::Error => {
            metrodeck_protocol::ClawtreeStatus::NeedsInput
        }
        _ => metrodeck_protocol::ClawtreeStatus::Idle,
    };
    {
        let mut swr = federated_agents_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in swr.values_mut() {
            for item in &mut slot.items {
                if item.entity_id == agent_id {
                    item.status = status;
                }
            }
        }
    }
    {
        let mut cache = federated_agents_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, list) in cache.values_mut() {
            for item in list.iter_mut() {
                if item.entity_id == agent_id {
                    item.status = status;
                }
            }
        }
    }
    {
        let mut ct_swr = federated_clawtree_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in ct_swr.values_mut() {
            for ct in &mut slot.items {
                if ct.entity_id.as_deref() == Some(agent_id) {
                    ct.status = ct_status;
                }
            }
        }
    }
}

/// Immediately insert or update a newly spawned remote agent in all in-memory federated caches so
/// `GET /api/v1/agents` includes it right away instead of serving a pre-spawn SWR/fallback list
/// that causes the session to disappear and reappear on busy hosts.
pub fn upsert_cached_federated_agent(spec: &AgentSessionSpec, peer_infra_id: &str) {
    if !is_valid_peer_returned_id(&spec.entity_id) {
        return;
    }
    if let Some(existing_owner) = cached_remote_session_route(&spec.entity_id) {
        if existing_owner.infra_id != peer_infra_id {
            tracing::warn!(
                agent_id = %spec.entity_id,
                owner_infra = %existing_owner.infra_id,
                caller_infra = %peer_infra_id,
                "Ignoring cross-peer federated agent cache overwrite"
            );
            return;
        }
    }

    let stale_ts = Instant::now()
        .checked_sub(FEDERATED_SWR_FRESH + Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    {
        let mut swr = federated_agents_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in swr.values_mut() {
            slot.items.retain(|a| a.entity_id != spec.entity_id);
            slot.items.insert(0, spec.clone());
            slot.last_fetched = stale_ts;
        }
    }
    {
        let mut cache = federated_agents_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = cache
            .entry(peer_infra_id.to_string())
            .or_insert_with(|| (Instant::now(), Vec::new()));
        entry.0 = Instant::now();
        entry.1.retain(|a| a.entity_id != spec.entity_id);
        entry.1.insert(0, spec.clone());
    }
}

/// Immediately evict a deleted remote agent from all in-memory federated caches so
/// `GET /api/v1/agents` and `GET /api/v1/clawtree/sessions` reflect shutdown without waiting for SWR.
pub fn evict_cached_federated_agent(agent_id: &str) {
    {
        let mut swr = federated_agents_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in swr.values_mut() {
            slot.items.retain(|a| a.entity_id != agent_id);
        }
    }
    {
        let mut cache = federated_agents_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, list) in cache.values_mut() {
            list.retain(|a| a.entity_id != agent_id);
        }
    }
    {
        let mut ct_swr = federated_clawtree_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in ct_swr.values_mut() {
            slot.items
                .retain(|ct| ct.entity_id.as_deref() != Some(agent_id));
        }
    }
}

/// Fetch live agent sessions from all reachable peer daemons and register their routes.
/// Uses stale-while-revalidate so repeated `/api/v1/agents` refreshes return immediately (<1ms)
/// while refreshing peer state in the background, and retains last-known sessions for
/// [`FEDERATED_AGENTS_GRACE`] across brief sleep/network blips.
pub async fn fetch_federated_agents(state: &AppState) -> Vec<AgentSessionSpec> {
    let (scope_key, known_infras) = peer_scope_key(state);
    if scope_key.is_empty() {
        return Vec::new();
    }

    let now = Instant::now();
    let cached_hit = {
        let mut swr = federated_agents_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let decision = match swr.get(&scope_key) {
            Some(slot) => decide_swr(
                Some(slot.last_fetched),
                slot.in_flight,
                now,
                FEDERATED_SWR_FRESH,
                FEDERATED_SWR_STALE,
            ),
            None => SwrDecision::FetchSync,
        };
        match decision {
            SwrDecision::ServeCached => swr.get(&scope_key).map(|s| (s.items.clone(), false)),
            SwrDecision::ServeCachedAndRefresh => {
                if let Some(slot) = swr.get_mut(&scope_key) {
                    slot.in_flight = true;
                    Some((slot.items.clone(), true))
                } else {
                    None
                }
            }
            SwrDecision::FetchSync => None,
        }
    };

    if let Some((items, should_refresh)) = cached_hit {
        if should_refresh {
            let state_bg = state.clone();
            let scope_bg = scope_key;
            let known_bg = known_infras;
            tokio::spawn(async move {
                let guard = SwrInFlightGuard::new(federated_agents_swr(), scope_bg);
                let updated = fetch_federated_agents_now(&state_bg, &known_bg).await;
                guard.commit(updated);
            });
        }
        return items;
    }

    let items = fetch_federated_agents_now(state, &known_infras).await;
    let mut swr = federated_agents_swr()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if swr.len() >= 16 && !swr.contains_key(&scope_key) {
        swr.clear();
    }
    swr.insert(
        scope_key,
        SwrSlot {
            last_fetched: Instant::now(),
            in_flight: false,
            items: items.clone(),
        },
    );
    items
}

async fn fetch_federated_agents_now(
    state: &AppState,
    known_infras: &HashSet<String>,
) -> Vec<AgentSessionSpec> {
    let fresh = fetch_federated_agents_fresh(state).await;
    let mut cache = federated_agents_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    merge_with_last_known(
        fresh,
        &mut cache,
        Instant::now(),
        FEDERATED_AGENTS_GRACE,
        known_infras,
    )
}

/// One round of live answers, per infra id. Peers that didn't answer are absent.
async fn fetch_federated_agents_fresh(state: &AppState) -> HashMap<String, Vec<AgentSessionSpec>> {
    let peers = discover_peer_daemons(state).await;
    if peers.is_empty() {
        return HashMap::new();
    }
    let Ok(client) = shared_peer_fast_client() else {
        return HashMap::new();
    };

    let futs = peers.into_iter().map(|peer| {
        let client = client.clone();
        async move {
            let url = format!("{}/api/v1/agents?local_only=true", peer.base_url);
            let fetched = tokio::time::timeout(Duration::from_millis(3000), async {
                let resp = send_peer_request_with_timeout(
                    state,
                    &peer,
                    &client,
                    reqwest::Method::GET,
                    &url,
                    None,
                    Duration::from_millis(2500),
                )
                .await
                .ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                let body: Value = read_bounded_json(resp, MAX_PEER_LIST_JSON_BYTES).await.ok()?;
                let arr = body.get("agents")?.as_array()?;
                let mut list = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Ok(mut spec) = serde_json::from_value::<AgentSessionSpec>(item.clone()) {
                        if !record_remote_session_route_checked(state, &spec.entity_id, &peer) {
                            continue;
                        }
                        spec.infra_id = Some(peer.infra_id.clone());
                        spec.host_id = peer.infra_id.clone();
                        list.push(spec);
                    }
                }
                Some((peer.infra_id.clone(), list))
            })
            .await;
            fetched.ok().flatten()
        }
    });

    futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect()
}

fn federated_approvals_fallback_cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (Vec<ApprovalItem>, std::time::Instant)>>
{
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, (Vec<ApprovalItem>, std::time::Instant)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Grace window for retaining a peer's last-known approvals/questions when a peer HTTP poll
/// transiently times out or errors during a heavy action/build (matches federated agent grace).
const FEDERATED_APPROVALS_FALLBACK_TTL: Duration = Duration::from_secs(90);

/// Immediately patch and invalidate cached federated approvals when a remote `approval.*` SSE
/// event arrives or a remote approval decision completes, so an immediate `refreshAll()` never
/// receives a stale SWR list that drops a brand-new question prompt or resurrects a decided one.
pub fn upsert_and_invalidate_federated_approval_cache(
    item: Option<&ApprovalItem>,
    peer_infra_id: Option<&str>,
) {
    // Security (FED-R8-H1): Never let Peer B overwrite or resolve a cached approval owned by Peer A.
    if let (Some(appr), Some(infra_id)) = (item, peer_infra_id) {
        if let Some(existing_owner) = cached_remote_approval_route(&appr.id) {
            if existing_owner.infra_id != infra_id {
                tracing::warn!(
                    approval_id = %appr.id,
                    owner_infra = %existing_owner.infra_id,
                    caller_infra = %infra_id,
                    "Ignoring cross-peer federated approval cache overwrite"
                );
                return;
            }
        }
    }

    let stale_ts = Instant::now()
        .checked_sub(FEDERATED_SWR_FRESH + Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    {
        let mut swr = federated_approvals_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(appr) = item {
            for (scope_key, slot) in swr.iter_mut() {
                let pending_only = scope_key.ends_with("::pending=true");
                slot.items.retain(|existing| existing.id != appr.id);
                if !pending_only || !appr.status.is_terminal() {
                    slot.items.insert(0, appr.clone());
                }
                // Force background revalidation on next read while serving the patched list now.
                slot.last_fetched = stale_ts;
            }
        } else {
            swr.clear();
        }
    }

    if let (Some(appr), Some(infra_id)) = (item, peer_infra_id) {
        let mut fallback = federated_approvals_fallback_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for pending_only in [false, true] {
            let key = format!("{infra_id}::{pending_only}");
            if let Some((list, at)) = fallback.get_mut(&key) {
                list.retain(|existing| existing.id != appr.id);
                if !pending_only || !appr.status.is_terminal() {
                    list.insert(0, appr.clone());
                }
                *at = Instant::now();
            }
        }
    }
}

/// Fetch live approvals/questions from all reachable peer daemons and register their routes.
/// Uses a 90s fallback cache ONLY when a peer request transiently times out or errors
/// (never when a peer responds cleanly with `[]`), so flaky links or busy peers executing
/// actions don't cause question cards to disappear and reappear on sync.
pub async fn fetch_federated_approvals(state: &AppState, pending_only: bool) -> Vec<ApprovalItem> {
    let (base_scope, _) = peer_scope_key(state);
    if base_scope.is_empty() {
        return Vec::new();
    }
    let scope_key = format!("{base_scope}::pending={pending_only}");
    let now = Instant::now();
    let cached_hit = {
        let mut swr = federated_approvals_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let decision = match swr.get(&scope_key) {
            Some(slot) => decide_swr(
                Some(slot.last_fetched),
                slot.in_flight,
                now,
                FEDERATED_SWR_FRESH,
                FEDERATED_SWR_STALE,
            ),
            None => SwrDecision::FetchSync,
        };
        match decision {
            SwrDecision::ServeCached => swr.get(&scope_key).map(|s| (s.items.clone(), false)),
            SwrDecision::ServeCachedAndRefresh => {
                if let Some(slot) = swr.get_mut(&scope_key) {
                    slot.in_flight = true;
                    Some((slot.items.clone(), true))
                } else {
                    None
                }
            }
            SwrDecision::FetchSync => None,
        }
    };

    if let Some((items, should_refresh)) = cached_hit {
        if should_refresh {
            let state_bg = state.clone();
            let scope_bg = scope_key;
            tokio::spawn(async move {
                let guard = SwrInFlightGuard::new(federated_approvals_swr(), scope_bg);
                let updated = fetch_federated_approvals_now(&state_bg, pending_only).await;
                guard.commit(updated);
            });
        }
        return items;
    }

    let items = fetch_federated_approvals_now(state, pending_only).await;
    let mut swr = federated_approvals_swr()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if swr.len() >= 16 && !swr.contains_key(&scope_key) {
        swr.clear();
    }
    swr.insert(
        scope_key,
        SwrSlot {
            last_fetched: Instant::now(),
            in_flight: false,
            items: items.clone(),
        },
    );
    items
}

async fn fetch_federated_approvals_now(state: &AppState, pending_only: bool) -> Vec<ApprovalItem> {
    let peers = discover_peer_daemons(state).await;
    if peers.is_empty() {
        return Vec::new();
    }
    let Ok(client) = shared_peer_fast_client() else {
        return Vec::new();
    };

    let futs = peers.into_iter().map(|peer| {
        let client = client.clone();
        async move {
            let cache_key = format!("{}::{}", peer.infra_id, pending_only);
            let url = format!(
                "{}/api/v1/approvals?local_only=true&pending_only={}",
                peer.base_url,
                if pending_only { "true" } else { "false" }
            );
            let fetched: Option<Vec<ApprovalItem>> = tokio::time::timeout(
                Duration::from_millis(3000),
                async {
                    let resp = send_peer_request_with_timeout(
                        state,
                        &peer,
                        &client,
                        reqwest::Method::GET,
                        &url,
                        None,
                        Duration::from_millis(2500),
                    )
                    .await
                    .ok()?;
                    if !resp.status().is_success() {
                        return None;
                    }
                    let body: Value = read_bounded_json(resp, MAX_PEER_LIST_JSON_BYTES).await.ok()?;
                    let arr = body.get("approvals")?.as_array()?;
                    let mut list = Vec::with_capacity(arr.len());
                    for item in arr {
                        if let Ok(appr) = serde_json::from_value::<ApprovalItem>(item.clone()) {
                            if !record_remote_approval_route_checked(state, &appr.id, &peer) {
                                continue;
                            }
                            list.push(appr);
                        }
                    }
                    Some(list)
                },
            )
            .await
            .ok()
            .flatten();

            if let Some(list) = fetched {
                let mut guard = federated_approvals_fallback_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.insert(cache_key, (list.clone(), std::time::Instant::now()));
                return Some(list);
            }

            // Transient timeout/error: retain last known peer approvals for up to 90s to prevent flicker
            let guard = federated_approvals_fallback_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached, at)) = guard.get(&cache_key) {
                if at.elapsed() < FEDERATED_APPROVALS_FALLBACK_TTL {
                    return Some(cached.clone());
                }
            }
            None
        }
    });

    futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .flatten()
        .collect()
}

pub async fn resolve_remote_approval_peer(
    state: &AppState,
    approval_id: &str,
) -> Option<PeerDaemon> {
    if state.store.get_approval(approval_id).is_ok() {
        return None;
    }
    if let Some(cached) = cached_remote_approval_route(approval_id) {
        return Some(cached);
    }
    let _ = fetch_federated_approvals_now(state, false).await;
    cached_remote_approval_route(approval_id)
}

/// Fetch live Clawtree sessions from all reachable peer daemons (SWR cached).
pub async fn fetch_federated_clawtree_sessions(state: &AppState) -> Vec<ClawtreeSession> {
    let (scope_key, _) = peer_scope_key(state);
    if scope_key.is_empty() {
        return Vec::new();
    }

    let now = Instant::now();
    let cached_hit = {
        let mut swr = federated_clawtree_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let decision = match swr.get(&scope_key) {
            Some(slot) => decide_swr(
                Some(slot.last_fetched),
                slot.in_flight,
                now,
                FEDERATED_SWR_FRESH,
                FEDERATED_SWR_STALE,
            ),
            None => SwrDecision::FetchSync,
        };
        match decision {
            SwrDecision::ServeCached => swr.get(&scope_key).map(|s| (s.items.clone(), false)),
            SwrDecision::ServeCachedAndRefresh => {
                if let Some(slot) = swr.get_mut(&scope_key) {
                    slot.in_flight = true;
                    Some((slot.items.clone(), true))
                } else {
                    None
                }
            }
            SwrDecision::FetchSync => None,
        }
    };

    if let Some((items, should_refresh)) = cached_hit {
        if should_refresh {
            let state_bg = state.clone();
            let scope_bg = scope_key;
            tokio::spawn(async move {
                let guard = SwrInFlightGuard::new(federated_clawtree_swr(), scope_bg);
                let updated = fetch_federated_clawtree_sessions_now(&state_bg).await;
                guard.commit(updated);
            });
        }
        return items;
    }

    let items = fetch_federated_clawtree_sessions_now(state).await;
    let mut swr = federated_clawtree_swr()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if swr.len() >= 16 && !swr.contains_key(&scope_key) {
        swr.clear();
    }
    swr.insert(
        scope_key,
        SwrSlot {
            last_fetched: Instant::now(),
            in_flight: false,
            items: items.clone(),
        },
    );
    items
}

async fn fetch_federated_clawtree_sessions_now(state: &AppState) -> Vec<ClawtreeSession> {
    let peers = discover_peer_daemons(state).await;
    if peers.is_empty() {
        return Vec::new();
    }
    let Ok(client) = shared_peer_fast_client() else {
        return Vec::new();
    };

    let futs = peers.into_iter().map(|peer| {
        let client = client.clone();
        async move {
            let url = format!("{}/api/v1/clawtree/sessions?local_only=true", peer.base_url);
            let fetched = tokio::time::timeout(Duration::from_millis(3000), async {
                let resp = send_peer_request_with_timeout(
                    state,
                    &peer,
                    &client,
                    reqwest::Method::GET,
                    &url,
                    None,
                    Duration::from_millis(2500),
                )
                .await
                .ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                let body: Value = read_bounded_json(resp, MAX_PEER_LIST_JSON_BYTES).await.ok()?;
                let arr = body.get("sessions")?.as_array()?;
                let mut list = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Ok(sess) = serde_json::from_value::<ClawtreeSession>(item.clone()) {
                        if let Some(ref eid) = sess.entity_id {
                            if !record_remote_session_route_checked(state, eid, &peer) {
                                continue;
                            }
                        }
                        list.push(sess);
                    }
                }
                Some(list)
            })
            .await;
            fetched.ok().flatten()
        }
    });

    futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .flatten()
        .collect()
}

/// Resolve the remote peer daemon owning `agent_id` (returns `None` if `agent_id` is local).
///
/// Never wipes `REMOTE_SESSION_ROUTES` on transient probe timeouts so brief Tailscale/mobile
/// hiccups preserve session routing instead of returning 404 or mixing up routes.
pub async fn resolve_remote_agent_peer(state: &AppState, agent_id: &str) -> Option<PeerDaemon> {
    if state.store.get_agent_session(agent_id).is_ok() {
        return None;
    }
    if let Some(cached) = cached_remote_session_route(agent_id) {
        // If our peer cache has a fresher reachable endpoint for the same infra (e.g. switched
        // from LAN to Tailscale MagicDNS), refresh the route in-place — but NEVER remove the
        // route if the cache entry is currently `None` (transient probe timeout).
        let maybe_fresh = {
            let cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache
                .values()
                .filter_map(|entry| {
                    entry
                        .peer
                        .as_ref()
                        .filter(|p| p.infra_id == cached.infra_id)
                        .map(|p| (entry.checked_at, p))
                })
                .max_by_key(|(checked_at, _)| *checked_at)
                .map(|(_, p)| p.clone())
        };
        if let Some(fresh) = maybe_fresh {
            if fresh.base_url != cached.base_url || fresh.auth_mode != cached.auth_mode {
                record_remote_session_route(agent_id, &fresh);
            }
            return Some(fresh);
        }
        return Some(cached);
    }
    let _ = fetch_federated_agents(state).await;
    cached_remote_session_route(agent_id)
}

/// Spawn a session directly on a peer `ae-daemon` so it runs live on that host and appears
/// immediately on both Desktop and Mobile.
pub async fn spawn_agent_on_peer(
    state: &AppState,
    peer: &PeerDaemon,
    mut req: SpawnAgentRequest,
) -> Result<(AgentSessionSpec, i64), String> {
    // Strip local-daemon routing fields so the peer runs the session locally on itself.
    req.infra_id = None;
    req.host_id = None;
    req.sandbox_id = None;
    req.execution_target = metrodeck_protocol::SessionExecutionTarget::Native;
    req.execution_distro = None;

    let client = shared_peer_lan_client()?;
    let url = format!("{}/api/v1/agents", peer.base_url);
    let payload = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    let resp = send_peer_request_with_timeout(
        state,
        peer,
        &client,
        reqwest::Method::POST,
        &url,
        Some(&payload),
        Duration::from_secs(120),
    )
    .await
    .map_err(|e| format!("peer daemon '{}' ({}) unreachable: {e}", peer.infra_name, peer.base_url))?;
    let status = resp.status();
    let body: Value = read_bounded_json(resp, MAX_PEER_INFO_JSON_BYTES)
        .await
        .map_err(|e| format!("invalid response from peer daemon '{}': {e}", peer.infra_name))?;
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("peer spawn failed");
        return Err(format!("peer daemon '{}': {msg}", peer.infra_name));
    }
    let agent_val = body
        .get("agent")
        .cloned()
        .ok_or_else(|| "peer daemon response missing 'agent'".to_string())?;
    let mut spec: AgentSessionSpec = serde_json::from_value(agent_val)
        .map_err(|e| format!("failed to parse peer agent: {e}"))?;
    if !is_valid_peer_returned_id(&spec.entity_id) {
        return Err(format!(
            "peer daemon '{}' returned invalid agent entity_id",
            peer.infra_name
        ));
    }
    spec.infra_id = Some(peer.infra_id.clone());
    spec.host_id = peer.infra_id.clone();
    record_remote_session_route_checked(state, &spec.entity_id, peer);
    upsert_cached_federated_agent(&spec, &peer.infra_id);

    let ev = state
        .store
        .append_event(
            "agent.spawned",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": spec.entity_id,
                "name": spec.name,
                "infra_id": peer.infra_id,
                "federated": true,
            }),
        )
        .map_err(|e| e.to_string())?;

    Ok((spec, ev.seq))
}

/// Security (SRV-R6-M3): Validate peer proxy paths to prevent path traversal (`..` segments,
/// backslashes `\`, protocol-relative `//`, encoded `%2e`/`%2f`/`%5c`, or control chars).
fn validate_peer_proxy_path(path_and_query: &str) -> Result<(), String> {
    if !path_and_query.starts_with('/') || path_and_query.starts_with("//") {
        return Err("peer proxy path must start with a single '/'".into());
    }
    if path_and_query.contains('\\')
        || path_and_query.contains('#')
        || path_and_query.chars().any(|c| c.is_control())
    {
        return Err("peer proxy path contains forbidden characters".into());
    }
    let path_only = path_and_query.split('?').next().unwrap_or(path_and_query);
    let lower_path = path_only.to_ascii_lowercase();
    if lower_path.contains("%2e") || lower_path.contains("%2f") || lower_path.contains("%5c") {
        return Err("peer proxy path cannot contain percent-encoded traversal sequences".into());
    }
    for seg in path_only.split('/') {
        if seg == ".." || seg == "." || seg.contains("..") {
            return Err("peer proxy path cannot contain '..' or '.' segments".into());
        }
    }
    Ok(())
}

pub async fn proxy_peer_get(
    state: &AppState,
    peer: &PeerDaemon,
    path_and_query: &str,
) -> Result<Value, String> {
    proxy_peer_get_with_timeout(state, peer, path_and_query, Duration::from_secs(15)).await
}

pub async fn proxy_peer_get_with_timeout(
    state: &AppState,
    peer: &PeerDaemon,
    path_and_query: &str,
    timeout: Duration,
) -> Result<Value, String> {
    validate_peer_proxy_path(path_and_query)?;
    let client = if timeout > Duration::from_secs(15) {
        shared_peer_long_client()?
    } else {
        shared_peer_get_client()?
    };
    let url = format!("{}{}", peer.base_url, path_and_query);
    let resp = send_peer_request_with_timeout(
        state,
        peer,
        &client,
        reqwest::Method::GET,
        &url,
        None,
        timeout,
    )
    .await
    .map_err(|e| format!("peer '{}' GET failed: {e}", peer.infra_name))?;
    let status = resp.status();
    let body: Value = read_bounded_json(resp, MAX_PEER_LIST_JSON_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(msg);
    }
    Ok(body)
}

pub async fn proxy_peer_get_bytes(
    state: &AppState,
    peer: &PeerDaemon,
    path_and_query: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, Option<String>), String> {
    validate_peer_proxy_path(path_and_query)?;
    let client = shared_peer_get_client()?;
    let url = format!("{}{}", peer.base_url, path_and_query);
    let resp = send_peer_request_with_timeout(
        state,
        peer,
        &client,
        reqwest::Method::GET,
        &url,
        None,
        Duration::from_secs(30),
    )
    .await
    .map_err(|e| format!("peer '{}' GET failed: {e}", peer.infra_name))?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if !status.is_success() {
        return Err(format!("peer '{}' returned HTTP {status}", peer.infra_name));
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, max_bytes)
        .await
        .map_err(|e| format!("peer '{}' response read failed: {e}", peer.infra_name))?;
    Ok((bytes, content_type))
}

pub async fn proxy_peer_post(
    state: &AppState,
    peer: &PeerDaemon,
    path: &str,
    payload: Option<&Value>,
) -> Result<Value, String> {
    proxy_peer_post_with_timeout(state, peer, path, payload, Duration::from_secs(15)).await
}

pub async fn proxy_peer_post_with_timeout(
    state: &AppState,
    peer: &PeerDaemon,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<Value, String> {
    validate_peer_proxy_path(path)?;
    let client = if timeout > Duration::from_secs(15) {
        shared_peer_long_client()?
    } else {
        shared_peer_lan_client()?
    };
    let url = format!("{}{}", peer.base_url, path);
    let resp = send_peer_request_with_timeout(
        state,
        peer,
        &client,
        reqwest::Method::POST,
        &url,
        payload,
        timeout,
    )
    .await
    .map_err(|e| format!("peer '{}' POST failed: {e}", peer.infra_name))?;
    let status = resp.status();
    let body: Value = read_bounded_json(resp, MAX_PEER_LIST_JSON_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(msg);
    }
    Ok(body)
}

pub async fn proxy_peer_patch(
    state: &AppState,
    peer: &PeerDaemon,
    path: &str,
    payload: Option<&Value>,
) -> Result<Value, String> {
    validate_peer_proxy_path(path)?;
    let client = shared_peer_lan_client()?;
    let url = format!("{}{}", peer.base_url, path);
    let resp = send_peer_request_with_timeout(
        state,
        peer,
        &client,
        reqwest::Method::PATCH,
        &url,
        payload,
        Duration::from_secs(15),
    )
    .await
    .map_err(|e| format!("peer '{}' PATCH failed: {e}", peer.infra_name))?;
    let status = resp.status();
    let body: Value = read_bounded_json(resp, MAX_PEER_INFO_JSON_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(msg);
    }
    Ok(body)
}

pub async fn proxy_peer_delete(
    state: &AppState,
    peer: &PeerDaemon,
    path: &str,
) -> Result<Value, String> {
    validate_peer_proxy_path(path)?;
    let client = shared_peer_get_client()?;
    let url = format!("{}{}", peer.base_url, path);
    let resp = send_peer_request_with_timeout(
        state,
        peer,
        &client,
        reqwest::Method::DELETE,
        &url,
        None,
        Duration::from_secs(8),
    )
    .await
    .map_err(|e| format!("peer '{}' DELETE failed: {e}", peer.infra_name))?;
    let status = resp.status();
    let body: Value = read_bounded_json(resp, MAX_PEER_INFO_JSON_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(msg);
    }
    Ok(body)
}

// -----------------------------------------------------------------------------
// Upstream Peer SSE Event Relay + Federated Integrations & Usage Aggregation
// -----------------------------------------------------------------------------

fn should_relay_peer_event(event_type: &str) -> bool {
    event_type.starts_with("agent.")
        || event_type.starts_with("approval.")
        || (event_type.starts_with("terminal.") && event_type != "terminal.peer_synced")
        || event_type == "entity.status_changed"
        || event_type == "usage.recorded"
}

fn peer_relay_poll_interval() -> Duration {
    if let Ok(raw) = std::env::var("AE_PEER_RELAY_POLL_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            return Duration::from_millis(ms.max(100));
        }
    }
    Duration::from_secs(3)
}

const PEER_RELAY_BACKOFF_SECS: [u64; 4] = [3, 10, 30, 60];
const PEER_RELAY_HEALTHY_STREAM_SECS: u64 = 30;
const MAX_PEER_SSE_LINE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeerRelayOutcome {
    delivered_events: u64,
    connected_duration: Duration,
}

impl PeerRelayOutcome {
    fn failed() -> Self {
        Self {
            delivered_events: 0,
            connected_duration: Duration::ZERO,
        }
    }

    fn was_healthy(&self) -> bool {
        self.delivered_events > 0
            || self.connected_duration >= Duration::from_secs(PEER_RELAY_HEALTHY_STREAM_SECS)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeerRelayBackoff {
    consecutive_failures: usize,
    delay: Duration,
    next_retry_at: Instant,
}

impl PeerRelayBackoff {
    fn record_outcome(prev: Option<Self>, outcome: PeerRelayOutcome, now: Instant) -> Self {
        if outcome.was_healthy() {
            let delay = Duration::from_secs(PEER_RELAY_BACKOFF_SECS[0]);
            Self {
                consecutive_failures: 0,
                delay,
                next_retry_at: now + delay,
            }
        } else {
            let fail_idx = prev
                .map(|p| p.consecutive_failures)
                .unwrap_or(0)
                .min(PEER_RELAY_BACKOFF_SECS.len() - 1);
            let delay = Duration::from_secs(PEER_RELAY_BACKOFF_SECS[fail_idx]);
            Self {
                consecutive_failures: (fail_idx + 1).min(PEER_RELAY_BACKOFF_SECS.len() - 1),
                delay,
                next_retry_at: now + delay,
            }
        }
    }
}

/// Append a raw SSE chunk into a byte buffer capped at `max_line_bytes`, splitting on `b'\n'`
/// BEFORE UTF-8 decoding so multi-byte UTF-8 characters split across TCP chunks never corrupt.
/// Returns `Err(())` if any single buffered line exceeds `max_line_bytes`.
fn drain_sse_lines_from_chunk(
    line_buf: &mut Vec<u8>,
    chunk: &[u8],
    max_line_bytes: usize,
) -> Result<Vec<String>, ()> {
    let mut lines = Vec::new();
    let mut rest = chunk;
    while let Some(nl_pos) = rest.iter().position(|&b| b == b'\n') {
        let part = &rest[..nl_pos];
        if line_buf.len().saturating_add(part.len()) > max_line_bytes {
            line_buf.clear();
            return Err(());
        }
        line_buf.extend_from_slice(part);
        if line_buf.last() == Some(&b'\r') {
            line_buf.pop();
        }
        let decoded = String::from_utf8_lossy(line_buf).into_owned();
        line_buf.clear();
        lines.push(decoded);
        rest = &rest[nl_pos + 1..];
    }
    if !rest.is_empty() {
        if line_buf.len().saturating_add(rest.len()) > max_line_bytes {
            line_buf.clear();
            return Err(());
        }
        line_buf.extend_from_slice(rest);
    }
    Ok(lines)
}

/// Continuously subscribe to live SSE streams from every reachable peer daemon (`?local_only=1`)
/// and republish their live session/approval events into this local core's event stream.
///
/// Guarantees:
/// - Loop-free: subscribes with `local_only=1` and tags relayed payloads with
///   `_relayed_from_infra_id`, ignoring any incoming event that already carries that tag.
/// - Subway-proof: remembers each peer's last seen `seq` and immediately calls
///   `drain_prompts_waiting_for_infra` whenever a peer connects or recovers from an outage.
pub fn spawn_peer_event_relay(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let cursors: std::sync::Arc<Mutex<HashMap<String, i64>>> =
            std::sync::Arc::new(Mutex::new(HashMap::new()));
        let backoffs: std::sync::Arc<Mutex<HashMap<String, PeerRelayBackoff>>> =
            std::sync::Arc::new(Mutex::new(HashMap::new()));
        let mut active_tasks: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        let poll_every = peer_relay_poll_interval();

        loop {
            // Reap finished relay tasks so dropped peers reconnect on the next sweep.
            active_tasks.retain(|_, h| !h.is_finished());

            let peers = discover_peer_daemons(&state).await;
            let live_ids: HashSet<String> = peers.iter().map(|p| p.infra_id.clone()).collect();
            // Stop relays for infras that were deleted from `managed_infras`.
            let configured_ids: HashSet<String> = state
                .store
                .list_managed_infras()
                .unwrap_or_default()
                .into_iter()
                .map(|i| i.id)
                .collect();
            active_tasks.retain(|id, h| {
                if !configured_ids.contains(id) {
                    h.abort();
                    return false;
                }
                true
            });
            if let Ok(mut guard) = cursors.lock() {
                guard.retain(|id, _| configured_ids.contains(id));
            }
            if let Ok(mut guard) = backoffs.lock() {
                guard.retain(|id, _| configured_ids.contains(id));
            }

            let now = Instant::now();
            let mut all_connected = true;
            for peer in peers {
                if !live_ids.contains(&peer.infra_id) {
                    continue;
                }
                // Only spawn an infra-prompt drain task when prompts are actually parked waiting
                // for this peer — avoids O(P) no-op task spawns every tick when queues are empty.
                if crate::engine::has_any_waiting_for_infra_prompts(&peer.infra_id) {
                    let drain_state = state.clone();
                    let drain_infra = peer.infra_id.clone();
                    tokio::spawn(async move {
                        let _ =
                            crate::engine::drain_prompts_waiting_for_infra(&drain_state, &drain_infra)
                                .await;
                    });
                }
                if active_tasks.contains_key(&peer.infra_id) {
                    continue;
                }
                all_connected = false;
                let in_backoff = backoffs
                    .lock()
                    .ok()
                    .and_then(|g| g.get(&peer.infra_id).copied())
                    .is_some_and(|b| now < b.next_retry_at);
                if in_backoff {
                    continue;
                }
                let state_bg = state.clone();
                let cursors_bg = std::sync::Arc::clone(&cursors);
                let backoffs_bg = std::sync::Arc::clone(&backoffs);
                let infra_id = peer.infra_id.clone();
                let infra_id_bg = infra_id.clone();
                let handle = tokio::spawn(async move {
                    let outcome = run_single_peer_sse_relay(state_bg, peer, cursors_bg).await;
                    if let Ok(mut guard) = backoffs_bg.lock() {
                        let prev = guard.get(&infra_id_bg).copied();
                        let next =
                            PeerRelayBackoff::record_outcome(prev, outcome, Instant::now());
                        guard.insert(infra_id_bg, next);
                    }
                });
                active_tasks.insert(infra_id, handle);
            }

            // When no peers are configured or every live peer already has an active SSE stream,
            // widen the steady-state sweep interval (unless explicitly overridden for tests).
            let sleep_for = if std::env::var_os("AE_PEER_RELAY_POLL_MS").is_none()
                && (configured_ids.is_empty() || all_connected)
            {
                poll_every.max(Duration::from_secs(12))
            } else {
                poll_every
            };
            tokio::time::sleep(sleep_for).await;
        }
    })
}

async fn run_single_peer_sse_relay(
    state: AppState,
    peer: PeerDaemon,
    cursors: std::sync::Arc<Mutex<HashMap<String, i64>>>,
) -> PeerRelayOutcome {
    // Peer is reachable: immediately flush any locally-queued subway prompts waiting on it.
    let _ = crate::engine::drain_prompts_waiting_for_infra(&state, &peer.infra_id).await;

    // Determine starting cursor: on first connect, anchor at the peer's current `latest_seq` so
    // we stream live changes without replaying ancient history into the local SQLite log.
    // Only record the cursor when `/healthz` succeeds with a valid `latest_seq`; if `/healthz`
    // fails, return early so we never pin the cursor to `0` and replay full history.
    let start_seq = {
        let existing = cursors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer.infra_id)
            .copied();
        if let Some(seq) = existing {
            seq
        } else {
            let Ok(health) = proxy_peer_get(&state, &peer, "/healthz").await else {
                return PeerRelayOutcome::failed();
            };
            let Some(probe_seq) = health.get("latest_seq").and_then(|n| n.as_i64()) else {
                return PeerRelayOutcome::failed();
            };
            cursors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(peer.infra_id.clone(), probe_seq);
            probe_seq
        }
    };

    let url = format!(
        "{}/api/v1/events/stream?after_seq={start_seq}&local_only=true",
        peer.base_url
    );

    if crate::extensions::validate_outbound_http_url(&url, &[]).is_err() {
        return PeerRelayOutcome::failed();
    }

    // Build hardened streaming client (connect timeout only; no total request timeout for SSE,
    // no redirects, no proxy, SSRF-blocking or mesh-pinned DNS resolver).
    let (client, transport_verified) = if peer.auth_mode == InfraAuthMode::Oidc {
        if peer.configured_auth_mode != InfraAuthMode::Oidc {
            return PeerRelayOutcome::failed();
        }
        let Some(tr) = resolve_secure_oidc_peer_transport(&url).await else {
            return PeerRelayOutcome::failed();
        };
        let built = match &tr {
            ValidatedOidcTransport::HttpsOrLoopback => reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(4))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(std::sync::Arc::new(
                    crate::net_security::SsrfBlockingResolver::allow_lan(),
                ))
                .build()
                .ok(),
            ValidatedOidcTransport::PinnedMesh { .. } => {
                crate::net_routes::pinned_streaming_client(&tr, Duration::from_secs(4))
            }
        };
        let Some(c) = built else {
            return PeerRelayOutcome::failed();
        };
        (c, true)
    } else {
        let Ok(c) = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(std::sync::Arc::new(
                crate::net_security::SsrfBlockingResolver::allow_lan(),
            ))
            .build()
        else {
            return PeerRelayOutcome::failed();
        };
        (c, true)
    };

    let initial_token = if peer.auth_mode != InfraAuthMode::Disabled {
        resolve_peer_auth_token_with_verified_transport(&state, &peer, false, transport_verified)
            .await
    } else {
        None
    };
    let mut req = client.get(&url).header("accept", "text/event-stream");
    if let Some(ref tok) = initial_token {
        req = req.bearer_auth(tok);
    }

    let Ok(Ok(mut resp)) = tokio::time::timeout(Duration::from_secs(5), req.send()).await else {
        return PeerRelayOutcome::failed();
    };
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && peer.auth_mode == InfraAuthMode::Oidc
        && transport_verified
    {
        if let Some(fresh) = resolve_peer_auth_token_with_verified_transport(
            &state,
            &peer,
            true,
            transport_verified,
        )
        .await
        {
            if Some(fresh.as_str()) != initial_token.as_deref() {
                let Ok(Ok(r2)) = tokio::time::timeout(
                    Duration::from_secs(5),
                    client
                        .get(&url)
                        .header("accept", "text/event-stream")
                        .bearer_auth(fresh)
                        .send(),
                )
                .await
                else {
                    return PeerRelayOutcome::failed();
                };
                resp = r2;
            }
        }
    }
    if !resp.status().is_success() {
        return PeerRelayOutcome::failed();
    }

    let connected_at = Instant::now();
    // Peer SSE relay just connected (e.g. startup or post-update restart): drop any stale
    // cached peer terminal list and notify connected UI clients to pull live terminals now.
    crate::vm_terminal::invalidate_peer_terminals_cache_for_db(&state.config.db_path);
    let _ = state.store.append_event(
        "terminal.peer_synced",
        None,
        None,
        json!({
            "infra_id": peer.infra_id,
            "infra_name": peer.infra_name,
            "_relayed_from_infra_id": peer.infra_id,
        }),
    );
    let mut delivered_events: u64 = 0;
    let mut line_buf: Vec<u8> = Vec::new();
    let mut last_transcript_ping: HashMap<String, Instant> = HashMap::new();

    loop {
        match tokio::time::timeout(Duration::from_secs(35), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let Ok(lines) =
                    drain_sse_lines_from_chunk(&mut line_buf, &chunk, MAX_PEER_SSE_LINE_BYTES)
                else {
                    tracing::warn!(
                        infra_id = %peer.infra_id,
                        max_bytes = MAX_PEER_SSE_LINE_BYTES,
                        "Peer SSE relay line exceeded maximum buffer size; closing stream"
                    );
                    break;
                };
                for raw_line in lines {
                    let Some(json_str) = raw_line.strip_prefix("data:") else {
                        continue;
                    };
                    let trimmed = json_str.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(ev) = serde_json::from_str::<metrodeck_protocol::ServerEvent>(trimmed)
                    else {
                        continue;
                    };
                    delivered_events = delivered_events.saturating_add(1);
                    // Advance peer cursor unconditionally so reconnections stay gap-free.
                    if let Ok(mut guard) = cursors.lock() {
                        let cur = guard.entry(peer.infra_id.clone()).or_insert(0);
                        if ev.seq > *cur {
                            *cur = ev.seq;
                        }
                    }
                    // Strict loop guard: never re-relay an already-relayed peer event.
                    if ev.payload.get("_relayed_from_infra_id").is_some() {
                        continue;
                    }
                    if !should_relay_peer_event(&ev.event_type) {
                        continue;
                    }
                    // Coalesce high-frequency transcript pings per remote agent (200ms).
                    if ev.event_type == "agent.transcript_updated" {
                        const MAX_TRANSCRIPT_PING_ENTRIES: usize = 512;
                        let key = ev.entity_id.clone().unwrap_or_default();
                        let now = Instant::now();
                        if last_transcript_ping
                            .get(&key)
                            .is_some_and(|prev| now.duration_since(*prev) < Duration::from_millis(200))
                        {
                            continue;
                        }
                        if !last_transcript_ping.contains_key(&key)
                            && last_transcript_ping.len() >= MAX_TRANSCRIPT_PING_ENTRIES
                        {
                            last_transcript_ping.retain(|_, prev| {
                                now.duration_since(*prev) < Duration::from_millis(200)
                            });
                            if last_transcript_ping.len() >= MAX_TRANSCRIPT_PING_ENTRIES {
                                if let Some(oldest_key) = last_transcript_ping
                                    .iter()
                                    .min_by_key(|(_, ts)| **ts)
                                    .map(|(k, _)| k.clone())
                                {
                                    last_transcript_ping.remove(&oldest_key);
                                }
                            }
                        }
                        last_transcript_ping.insert(key, now);
                    }

                    // Security (FED-R8-H1): Keep routing tables warm with strict ownership checks
                    // so a peer can never overwrite or evict a local session/approval or another
                    // peer's existing route via forged SSE events.
                    if ev.event_type.starts_with("agent.") {
                        if let Some(ref aid) = ev.entity_id {
                            if ev.event_type == "agent.shutdown" {
                                if state.store.get_agent_session(aid).is_ok()
                                    || cached_remote_session_route(aid)
                                        .is_some_and(|owner| owner.infra_id != peer.infra_id)
                                {
                                    continue;
                                }
                                forget_remote_session_route_for_peer(aid, &peer.infra_id);
                            } else if !record_remote_session_route_checked(&state, aid, &peer) {
                                continue;
                            }
                            if ev.event_type == "agent.spawned" {
                                if let Ok(mut spawned_spec) =
                                    serde_json::from_value::<AgentSessionSpec>(ev.payload.clone())
                                {
                                    if is_valid_peer_returned_id(&spawned_spec.entity_id)
                                        && record_remote_session_route_checked(
                                            &state,
                                            &spawned_spec.entity_id,
                                            &peer,
                                        )
                                    {
                                        spawned_spec.infra_id = Some(peer.infra_id.clone());
                                        spawned_spec.host_id = peer.infra_id.clone();
                                        upsert_cached_federated_agent(&spawned_spec, &peer.infra_id);
                                    }
                                }
                            }
                        }
                    } else if ev.event_type.starts_with("approval.") {
                        let parsed_appr =
                            serde_json::from_value::<ApprovalItem>(ev.payload.clone()).ok();
                        let appr_id = ev
                            .entity_id
                            .as_deref()
                            .or_else(|| ev.payload.get("id").and_then(Value::as_str))
                            .or_else(|| parsed_appr.as_ref().map(|a| a.id.as_str()));
                        if let Some(appr_id) = appr_id {
                            if !record_remote_approval_route_checked(&state, appr_id, &peer) {
                                continue;
                            }
                        }
                        if let Some(ref appr) = parsed_appr {
                            if !record_remote_approval_route_checked(&state, &appr.id, &peer) {
                                continue;
                            }
                        }
                        upsert_and_invalidate_federated_approval_cache(
                            parsed_appr.as_ref(),
                            Some(&peer.infra_id),
                        );
                    }

                    let mut payload = ev.payload;
                    let mut entity_id = ev.entity_id;
                    if ev.event_type.starts_with("terminal.") {
                        crate::vm_terminal::invalidate_peer_terminals_cache_for_db(
                            &state.config.db_path,
                        );
                        if let Some(obj) = payload.as_object_mut() {
                            if let Some(term_val) = obj.get("terminal").cloned() {
                                if let Ok(remote_term) =
                                    serde_json::from_value::<metrodeck_protocol::VmTerminalSession>(
                                        term_val,
                                    )
                                {
                                    let rewritten = crate::vm_terminal::rewrite_peer_terminal_meta(
                                        remote_term,
                                        &peer.infra_id,
                                        &peer.infra_name,
                                    );
                                    entity_id = Some(rewritten.id.clone());
                                    if let Ok(v) = serde_json::to_value(&rewritten) {
                                        obj.insert("terminal".to_string(), v);
                                    }
                                }
                            } else if ev.event_type == "terminal.closed" {
                                if let Some(remote_id) = obj
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .or(entity_id.as_deref())
                                    .map(String::from)
                                {
                                    let peer_term_id =
                                        crate::vm_terminal::encode_peer_terminal_id(
                                            &peer.infra_id,
                                            &remote_id,
                                        );
                                    entity_id = Some(peer_term_id.clone());
                                    obj.insert("id".to_string(), Value::String(peer_term_id));
                                }
                            }
                        }
                    }
                    if let Some(obj) = payload.as_object_mut() {
                        obj.entry("infra_id".to_string())
                            .or_insert_with(|| Value::String(peer.infra_id.clone()));
                        obj.entry("infra_name".to_string())
                            .or_insert_with(|| Value::String(peer.infra_name.clone()));
                        obj.insert(
                            "_relayed_from_infra_id".to_string(),
                            Value::String(peer.infra_id.clone()),
                        );
                    }
                    if ev.event_type == "agent.transcript_updated" {
                        state.store.broadcast_ephemeral_event(
                            ev.event_type,
                            entity_id,
                            ev.project_id,
                            payload,
                        );
                    } else {
                        let _ = state.store.append_event(
                            ev.event_type,
                            entity_id,
                            ev.project_id,
                            payload,
                        );
                    }
                }
            }
            // Stream closed, error, or keepalive silence > 35s -> exit task so supervisor reconnects.
            _ => break,
        }
    }

    PeerRelayOutcome {
        delivered_events,
        connected_duration: connected_at.elapsed(),
    }
}

/// Fetch projects from all reachable peer compute nodes (`GET /api/v1/projects?local_only=true`)
/// with SWR caching (5s fresh / 60s stale) so repeated `/api/v1/projects` calls return in <1ms.
pub async fn federated_list_projects(state: &AppState) -> Vec<metrodeck_protocol::Project> {
    let (scope_key, _) = peer_scope_key(state);
    if scope_key.is_empty() {
        return Vec::new();
    }

    let now = Instant::now();
    let cached_hit = {
        let mut swr = federated_projects_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let decision = match swr.get(&scope_key) {
            Some(slot) => decide_swr(
                Some(slot.last_fetched),
                slot.in_flight,
                now,
                FEDERATED_SWR_FRESH,
                FEDERATED_SWR_STALE,
            ),
            None => SwrDecision::FetchSync,
        };
        match decision {
            SwrDecision::ServeCached => swr.get(&scope_key).map(|s| (s.items.clone(), false)),
            SwrDecision::ServeCachedAndRefresh => {
                if let Some(slot) = swr.get_mut(&scope_key) {
                    slot.in_flight = true;
                    Some((slot.items.clone(), true))
                } else {
                    None
                }
            }
            SwrDecision::FetchSync => None,
        }
    };

    if let Some((items, should_refresh)) = cached_hit {
        if should_refresh {
            let state_bg = state.clone();
            let scope_bg = scope_key;
            tokio::spawn(async move {
                let guard = SwrInFlightGuard::new(federated_projects_swr(), scope_bg);
                let updated = federated_list_projects_now(&state_bg).await;
                guard.commit(updated);
            });
        }
        return items;
    }

    let items = federated_list_projects_now(state).await;
    let mut swr = federated_projects_swr()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if swr.len() >= 16 && !swr.contains_key(&scope_key) {
        swr.clear();
    }
    swr.insert(
        scope_key,
        SwrSlot {
            last_fetched: Instant::now(),
            in_flight: false,
            items: items.clone(),
        },
    );
    items
}

async fn federated_list_projects_now(state: &AppState) -> Vec<metrodeck_protocol::Project> {
    let peers = discover_peer_daemons(state).await;
    if peers.is_empty() {
        return Vec::new();
    }
    let Ok(client) = shared_peer_fast_client() else {
        return Vec::new();
    };
    let futs = peers.into_iter().map(|peer| {
        let st = state.clone();
        let client = client.clone();
        async move {
            let url = format!("{}/api/v1/projects?local_only=true", peer.base_url);
            let res = tokio::time::timeout(
                Duration::from_millis(3000),
                send_peer_request_with_timeout(
                    &st,
                    &peer,
                    &client,
                    reqwest::Method::GET,
                    &url,
                    None,
                    Duration::from_millis(2500),
                ),
            )
            .await;
            let Ok(Ok(resp)) = res else {
                return Vec::new();
            };
            if !resp.status().is_success() {
                return Vec::new();
            }
            let Ok(body) = read_bounded_json::<Value>(resp, MAX_PEER_LIST_JSON_BYTES).await else {
                return Vec::new();
            };
            body.get("projects")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| {
                            serde_json::from_value::<metrodeck_protocol::Project>(v.clone()).ok()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        }
    });
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for list in futures_util::future::join_all(futs).await {
        for proj in list {
            if seen.insert(proj.id.clone()) {
                out.push(proj);
            }
        }
    }
    out
}

/// Fetch connected AI/Git provider integrations from all reachable peer compute nodes
/// (`GET /api/v1/integrations?local_only=true`) with SWR caching (5s fresh / 60s stale).
pub async fn federated_list_integrations(state: &AppState) -> Vec<Value> {
    let (scope_key, _) = peer_scope_key(state);
    if scope_key.is_empty() {
        return Vec::new();
    }

    let now = Instant::now();
    let cached_hit = {
        let mut swr = federated_integrations_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let decision = match swr.get(&scope_key) {
            Some(slot) => decide_swr(
                Some(slot.last_fetched),
                slot.in_flight,
                now,
                FEDERATED_SWR_FRESH,
                FEDERATED_SWR_STALE,
            ),
            None => SwrDecision::FetchSync,
        };
        match decision {
            SwrDecision::ServeCached => swr.get(&scope_key).map(|s| (s.items.clone(), false)),
            SwrDecision::ServeCachedAndRefresh => {
                if let Some(slot) = swr.get_mut(&scope_key) {
                    slot.in_flight = true;
                    Some((slot.items.clone(), true))
                } else {
                    None
                }
            }
            SwrDecision::FetchSync => None,
        }
    };

    if let Some((items, should_refresh)) = cached_hit {
        if should_refresh {
            let state_bg = state.clone();
            let scope_bg = scope_key;
            tokio::spawn(async move {
                let guard = SwrInFlightGuard::new(federated_integrations_swr(), scope_bg);
                let updated = federated_list_integrations_now(&state_bg).await;
                guard.commit(updated);
            });
        }
        return items;
    }

    let items = federated_list_integrations_now(state).await;
    let mut swr = federated_integrations_swr()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if swr.len() >= 16 && !swr.contains_key(&scope_key) {
        swr.clear();
    }
    swr.insert(
        scope_key,
        SwrSlot {
            last_fetched: Instant::now(),
            in_flight: false,
            items: items.clone(),
        },
    );
    items
}

async fn federated_list_integrations_now(state: &AppState) -> Vec<Value> {
    let peers = discover_peer_daemons(state).await;
    if peers.is_empty() {
        return Vec::new();
    }
    let Ok(client) = shared_peer_fast_client() else {
        return Vec::new();
    };
    let futs = peers.into_iter().map(|peer| {
        let st = state.clone();
        let client = client.clone();
        async move {
            let url = format!("{}/api/v1/integrations?local_only=true", peer.base_url);
            let res = tokio::time::timeout(
                Duration::from_millis(3000),
                send_peer_request_with_timeout(
                    &st,
                    &peer,
                    &client,
                    reqwest::Method::GET,
                    &url,
                    None,
                    Duration::from_millis(2500),
                ),
            )
            .await;
            let Ok(Ok(resp)) = res else {
                return None;
            };
            if !resp.status().is_success() {
                return None;
            }
            let Ok(body) = read_bounded_json::<Value>(resp, MAX_PEER_LIST_JSON_BYTES).await else {
                return None;
            };
            let items = body
                .get("integrations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Some(json!({
                "infra_id": peer.infra_id,
                "infra_name": peer.infra_name,
                "integrations": items,
            }))
        }
    });
    futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect()
}

fn normalize_usage_account_label(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip redundant parenthetical org suffix like "alex@example.com (alex@example.com's Organization)"
    if let Some((before_paren, _)) = trimmed.split_once('(') {
        let candidate = before_paren.trim();
        if candidate.contains('@') && !candidate.contains(' ') {
            return Some(candidate.to_ascii_lowercase());
        }
    }
    Some(trimmed.to_ascii_lowercase())
}

fn subscription_richness_score(sub: &metrodeck_protocol::IntegrationUsageSummary) -> (u8, usize, u8, chrono::DateTime<chrono::Utc>) {
    let has_active_pct = u8::from(
        sub.windows.iter().any(|w| w.used_pct >= 0.5)
            || sub.session_window.as_ref().is_some_and(|w| w.used_pct >= 0.5)
            || sub.weekly_window.as_ref().is_some_and(|w| w.used_pct >= 0.5),
    );
    let win_count = if !sub.windows.is_empty() {
        sub.windows.len()
    } else {
        usize::from(sub.session_window.is_some()) + usize::from(sub.weekly_window.is_some())
    };
    let has_plan = u8::from(sub.plan_label.as_deref().is_some_and(|p| !p.trim().is_empty()));
    (has_active_pct, win_count, has_plan, sub.last_updated_at)
}

fn strip_peer_suffix(name: &str, peer_name: &str) -> String {
    let suffix = format!(" ({peer_name})");
    name.strip_suffix(&suffix).unwrap_or(name).trim().to_string()
}

pub(crate) fn merge_peer_usage_summaries(
    mut local: metrodeck_protocol::UsageSummaryResponse,
    peer_summaries: Vec<(String, String, metrodeck_protocol::UsageSummaryResponse)>,
) -> metrodeck_protocol::UsageSummaryResponse {
    let mut existing_sub_keys: Vec<(
        metrodeck_protocol::AiProviderKind,
        Option<String>,
        bool, // true if sourced from a remote peer only so far
        String, // original peer name if remote-only
    )> = local
        .subscriptions
        .iter()
        .map(|s| {
            (
                s.provider.clone(),
                normalize_usage_account_label(s.account_label.as_deref()),
                false,
                String::new(),
            )
        })
        .collect();

    for (peer_id, peer_name, remote) in peer_summaries {
        for mut sub in remote.subscriptions {
            let norm_account = normalize_usage_account_label(sub.account_label.as_deref());
            let dup_idx = existing_sub_keys.iter().position(|(prov, acc, _, _)| {
                *prov == sub.provider && acc.is_some() && *acc == norm_account
            });
            if let Some(idx) = dup_idx {
                let current_score = subscription_richness_score(&local.subscriptions[idx]);
                let remote_score = subscription_richness_score(&sub);
                let existing_id = local.subscriptions[idx].integration_id.clone();
                let existing_name = local.subscriptions[idx].name.clone();
                let existing_plan = local.subscriptions[idx].plan_label.clone();
                let existing_account = local.subscriptions[idx].account_label.clone();
                let was_remote_only = existing_sub_keys[idx].2;
                let prev_peer_name = existing_sub_keys[idx].3.clone();

                if remote_score > current_score {
                    sub.integration_id = existing_id;
                    if sub.plan_label.is_none() {
                        sub.plan_label = existing_plan;
                    }
                    if sub.account_label.is_none() {
                        sub.account_label = existing_account;
                    }
                    sub.name = if was_remote_only && prev_peer_name != peer_name {
                        strip_peer_suffix(&existing_name, &prev_peer_name)
                    } else {
                        existing_name
                    };
                    local.subscriptions[idx] = sub;
                } else if was_remote_only && prev_peer_name != peer_name {
                    // Collapsed across multiple peers -> drop the single-peer "(homelab)" suffix
                    local.subscriptions[idx].name =
                        strip_peer_suffix(&existing_name, &prev_peer_name);
                }
                existing_sub_keys[idx].2 = false;
            } else {
                sub.integration_id = format!("{}::{}", peer_id, sub.integration_id);
                if !peer_name.is_empty() && !sub.name.contains(&peer_name) {
                    sub.name = format!("{} ({})", sub.name, peer_name);
                }
                existing_sub_keys.push((
                    sub.provider.clone(),
                    norm_account,
                    true,
                    peer_name.clone(),
                ));
                local.subscriptions.push(sub);
            }
        }

        let mut added_api_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for mut api_int in remote.api_integrations {
            let norm_account = normalize_usage_account_label(api_int.account_label.as_deref());
            let dup_idx = local.api_integrations.iter().position(|existing| {
                existing.provider == api_int.provider
                    && norm_account.is_some()
                    && normalize_usage_account_label(existing.account_label.as_deref())
                        == norm_account
            });
            if let Some(idx) = dup_idx {
                // Same billed API account across machines — keep the higher reported period totals
                // rather than double-counting identical org spend.
                let ex = &mut local.api_integrations[idx];
                if api_int.period_spend_usd > ex.period_spend_usd {
                    let delta_usd = api_int.period_spend_usd - ex.period_spend_usd;
                    ex.period_spend_usd = api_int.period_spend_usd;
                    ex.input_tokens = ex.input_tokens.max(api_int.input_tokens);
                    ex.output_tokens = ex.output_tokens.max(api_int.output_tokens);
                    ex.request_count = ex.request_count.max(api_int.request_count);
                    let pkey = ex.provider.as_str().to_string();
                    if let Some(seg) = local
                        .api_cost_bar
                        .segments
                        .iter_mut()
                        .find(|s| s.provider_key == pkey)
                    {
                        seg.spend_usd = ((seg.spend_usd + delta_usd) * 10_000.0).round() / 10_000.0;
                    }
                }
            } else {
                let raw_id = api_int.integration_id.clone();
                added_api_ids.insert(raw_id);
                api_int.integration_id = format!("{}::{}", peer_id, api_int.integration_id);
                if !peer_name.is_empty() && !api_int.name.contains(&peer_name) {
                    api_int.name = format!("{} ({})", api_int.name, peer_name);
                }
                local.api_integrations.push(api_int);
            }
        }

        // Merge distinct remote API spend segments into the unified API cost bar.
        for seg in remote.api_cost_bar.segments {
            let seg_matches_added = seg.integration_ids.is_empty()
                || seg.integration_ids.iter().any(|id| added_api_ids.contains(id));
            if !seg_matches_added || seg.spend_usd <= 0.0 {
                continue;
            }
            if let Some(existing) = local
                .api_cost_bar
                .segments
                .iter_mut()
                .find(|s| s.provider_key == seg.provider_key)
            {
                existing.spend_usd =
                    ((existing.spend_usd + seg.spend_usd) * 10_000.0).round() / 10_000.0;
                existing.input_tokens = existing.input_tokens.saturating_add(seg.input_tokens);
                existing.output_tokens = existing.output_tokens.saturating_add(seg.output_tokens);
                existing.request_count = existing.request_count.saturating_add(seg.request_count);
                for id in seg.integration_ids {
                    let prefixed = format!("{peer_id}::{id}");
                    if !existing.integration_ids.contains(&prefixed) {
                        existing.integration_ids.push(prefixed);
                    }
                }
            } else {
                let mut merged_seg = seg;
                merged_seg.integration_ids = merged_seg
                    .integration_ids
                    .into_iter()
                    .map(|id| format!("{peer_id}::{id}"))
                    .collect();
                local.api_cost_bar.segments.push(merged_seg);
            }
        }
    }

    // Recompute unified API cost bar totals and percentage shares cleanly.
    let seg_total: f64 = local
        .api_cost_bar
        .segments
        .iter()
        .map(|s| s.spend_usd.max(0.0))
        .sum();
    let total_spend = ((seg_total.max(local.api_cost_bar.total_spend_usd)) * 10_000.0).round() / 10_000.0;
    local.api_cost_bar.total_spend_usd = total_spend;
    let budget = local.api_cost_bar.budget_usd.max(0.0);
    local.api_cost_bar.remaining_budget_usd = if budget > 0.0 {
        ((budget - total_spend).max(0.0) * 10_000.0).round() / 10_000.0
    } else {
        0.0
    };
    local.api_cost_bar.budget_used_pct = if budget > 0.0 {
        ((total_spend / budget) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    for seg in &mut local.api_cost_bar.segments {
        seg.share_of_spend_pct = if total_spend > 0.0 {
            ((seg.spend_usd / total_spend) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        seg.share_of_budget_pct = if budget > 0.0 {
            ((seg.spend_usd / budget) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
    }

    local
}

/// How long a remote peer's last-known usage summary is retained across transient timeouts,
/// sleep/wake cycles, or brief peer-discovery blips so Limits & Spend never vanishes for minutes.
const FEDERATED_USAGE_GRACE: Duration = Duration::from_secs(10 * 60);

type UsagePeerCache = Mutex<HashMap<String, (Instant, String, metrodeck_protocol::UsageSummaryResponse)>>;

fn federated_usage_cache() -> &'static UsagePeerCache {
    static CACHE: OnceLock<UsagePeerCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn merge_peer_usage_with_last_known(
    fresh: Vec<(String, String, metrodeck_protocol::UsageSummaryResponse)>,
    cache: &mut HashMap<String, (Instant, String, metrodeck_protocol::UsageSummaryResponse)>,
    now: Instant,
    grace: Duration,
    known_infras: &HashSet<String>,
) -> Vec<(String, String, metrodeck_protocol::UsageSummaryResponse)> {
    cache.retain(|id, (at, _, _)| {
        known_infras.contains(id) && now.saturating_duration_since(*at) < grace
    });

    let mut by_peer: HashMap<String, (String, metrodeck_protocol::UsageSummaryResponse)> =
        HashMap::new();
    for (id, (_, peer_name, summary)) in cache.iter() {
        by_peer.insert(id.clone(), (peer_name.clone(), summary.clone()));
    }
    for (id, peer_name, summary) in fresh {
        cache.insert(id.clone(), (now, peer_name.clone(), summary.clone()));
        by_peer.insert(id, (peer_name, summary));
    }

    let mut out: Vec<(String, String, metrodeck_protocol::UsageSummaryResponse)> = by_peer
        .into_iter()
        .map(|(id, (peer_name, summary))| (id, peer_name, summary))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

async fn fetch_federated_usage_summaries_now(
    state: &AppState,
    known_infras: &HashSet<String>,
    force_refresh: bool,
) -> Vec<UsagePeerSummaryItem> {
    let peers = discover_peer_daemons(state).await;
    let timeout_ms = if force_refresh { 10_000 } else { 8_500 };
    let fresh_peer_summaries: Vec<UsagePeerSummaryItem> = if peers.is_empty() {
        Vec::new()
    } else {
        let futs = peers.into_iter().map(|peer| {
            let st = state.clone();
            async move {
                let res = if force_refresh {
                    tokio::time::timeout(
                        Duration::from_millis(timeout_ms),
                        proxy_peer_post(
                            &st,
                            &peer,
                            "/api/v1/usage/refresh?local_only=true",
                            None,
                        ),
                    )
                    .await
                } else {
                    tokio::time::timeout(
                        Duration::from_millis(timeout_ms),
                        proxy_peer_get(&st, &peer, "/api/v1/usage/summary?local_only=true"),
                    )
                    .await
                };
                let Ok(Ok(body)) = res else {
                    return None;
                };
                let parsed =
                    serde_json::from_value::<metrodeck_protocol::UsageSummaryResponse>(body).ok()?;
                Some((peer.infra_id, peer.infra_name, parsed))
            }
        });

        futures_util::future::join_all(futs)
            .await
            .into_iter()
            .flatten()
            .collect()
    };

    let mut cache = federated_usage_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    merge_peer_usage_with_last_known(
        fresh_peer_summaries,
        &mut cache,
        Instant::now(),
        FEDERATED_USAGE_GRACE,
        known_infras,
    )
}

/// Merge remote peer subscription quotas & API usage summaries into the local `UsageSummaryResponse`
/// so a desktop or client-only mobile core automatically displays quotas from Homelab and all other
/// compute nodes on the user's account, collapsing identical provider + account rows cleanly.
/// Uses SWR caching (5s fresh / 60s stale) when `!force_refresh` so `/api/v1/usage/summary`
/// returns in <1ms from warm cache and refreshes peers in the background.
pub async fn federated_merge_usage_summary(
    state: &AppState,
    local: metrodeck_protocol::UsageSummaryResponse,
    force_refresh: bool,
) -> metrodeck_protocol::UsageSummaryResponse {
    let (scope_key, known_infras) = peer_scope_key(state);
    if scope_key.is_empty() {
        return local;
    }

    if !force_refresh {
        let now = Instant::now();
        let cached_hit = {
            let mut swr = federated_usage_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let decision = match swr.get(&scope_key) {
                Some(slot) => decide_swr(
                    Some(slot.last_fetched),
                    slot.in_flight,
                    now,
                    FEDERATED_SWR_FRESH,
                    FEDERATED_SWR_STALE,
                ),
                None => SwrDecision::FetchSync,
            };
            match decision {
                SwrDecision::ServeCached => swr.get(&scope_key).map(|s| (s.items.clone(), false)),
                SwrDecision::ServeCachedAndRefresh => {
                    if let Some(slot) = swr.get_mut(&scope_key) {
                        slot.in_flight = true;
                        Some((slot.items.clone(), true))
                    } else {
                        None
                    }
                }
                SwrDecision::FetchSync => None,
            }
        };

        if let Some((peer_summaries, should_refresh)) = cached_hit {
            if should_refresh {
                let state_bg = state.clone();
                let scope_bg = scope_key;
                let known_bg = known_infras;
                tokio::spawn(async move {
                    let guard = SwrInFlightGuard::new(federated_usage_swr(), scope_bg);
                    let updated =
                        fetch_federated_usage_summaries_now(&state_bg, &known_bg, false).await;
                    guard.commit(updated);
                });
            }
            if peer_summaries.is_empty() {
                return local;
            }
            return merge_peer_usage_summaries(local, peer_summaries);
        }
    }

    let effective_peer_summaries =
        fetch_federated_usage_summaries_now(state, &known_infras, force_refresh).await;
    {
        let mut swr = federated_usage_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if swr.len() >= 16 && !swr.contains_key(&scope_key) {
            swr.clear();
        }
        swr.insert(
            scope_key,
            SwrSlot {
                last_fetched: Instant::now(),
                in_flight: false,
                items: effective_peer_summaries.clone(),
            },
        );
    }

    if effective_peer_summaries.is_empty() {
        return local;
    }

    merge_peer_usage_summaries(local, effective_peer_summaries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

    #[tokio::test]
    async fn peer_oidc_tokens_refused_over_plaintext_http_or_unconfigured_peer() {
        // Machine-independent cases; mesh cases are covered in `net_routes` with simulated tunnels.
        assert!(is_secure_oidc_peer_url_sync("https://homelab.tail.ts.net:8420"));
        assert!(is_secure_oidc_peer_url_sync("http://127.0.0.1:8420"));
        assert!(is_secure_oidc_peer_url_sync("http://localhost:8420"));
        assert!(is_secure_oidc_peer_url_sync("http://[::1]:8420"));
        assert!(!is_secure_oidc_peer_url_sync("http://192.168.1.50:8420"));
        assert!(!is_secure_oidc_peer_url_sync("http://localhost.evil.com:8420"));
        assert!(!is_secure_oidc_peer_url_sync("http://100.63.255.255:8430"));
        assert!(!is_secure_oidc_peer_url_sync("http://100.128.0.1:8430"));
        assert!(!is_secure_oidc_peer_url_sync("http://10.100.70.1:8430"));
        assert!(!is_secure_oidc_peer_url_sync("http://100.100.100.200:8430"));
        // A MagicDNS name is not trusted from the URL alone (DNS could be hostile).
        assert!(!is_secure_oidc_peer_url_sync("http://homelab.tail1234.ts.net:8430"));

        let tmp = std::env::temp_dir().join(format!("ae-peer-sec-{}", uuid::Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        let plaintext_peer = PeerDaemon {
            infra_id: "homelab".into(),
            infra_name: "Homelab".into(),
            base_url: "http://192.168.1.50:8420".into(),
            hosts: vec!["192.168.1.50".into()],
            auth_mode: InfraAuthMode::Oidc,
            configured_auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: Some("https://accounts.google.com".into()),
        };
        assert!(resolve_peer_auth_token(&state, &plaintext_peer, false).await.is_none());

        let unconfigured_peer = PeerDaemon {
            infra_id: "homelab2".into(),
            infra_name: "Homelab2".into(),
            base_url: "https://homelab.example.com".into(),
            hosts: vec!["homelab.example.com".into()],
            auth_mode: InfraAuthMode::Oidc,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        assert!(resolve_peer_auth_token(&state, &unconfigured_peer, false).await.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn magicdns_names_only_count_when_they_resolve_to_tailscale() {
        // Resolves via public DNS to non-Tailscale (or nothing): must not be trusted.
        assert!(!is_secure_oidc_peer_transport("http://not-a-real-node.example.ts.net:8430").await);
        assert!(!is_secure_oidc_peer_transport("http://evil.ts.net.example.com:8430").await);
        assert!(!is_secure_oidc_peer_transport("http://192.168.77.95:8430").await);
        assert!(is_secure_oidc_peer_transport("https://homelab.example.com").await);
        // Cloud metadata inside 100.64/10 is never trusted, mesh or not.
        assert!(!is_secure_oidc_peer_transport("http://100.100.100.200:8430").await);
    }

    #[test]
    fn oidc_peers_prefer_an_endpoint_the_token_may_be_sent_to() {
        let reachable = vec![
            (0, "http://192.168.77.95:8430".to_string(), InfraAuthMode::Oidc, false),
            (9, "http://labhost.tail.ts.net:8430".to_string(), InfraAuthMode::Oidc, true),
            (10, "http://100.86.10.5:8430".to_string(), InfraAuthMode::Oidc, true),
        ];
        assert_eq!(
            pick_peer_endpoint(reachable.clone(), InfraAuthMode::Oidc).map(|(u, _)| u).as_deref(),
            Some("http://labhost.tail.ts.net:8430"),
            "OIDC skips plaintext LAN, then takes the MagicDNS name: macOS ATS lets the app's web view \
             open ts.net names (Info.plist exception) but blocks plaintext to Tailscale IPs"
        );
        assert_eq!(
            pick_peer_endpoint(reachable, InfraAuthMode::PairingToken).map(|(u, _)| u).as_deref(),
            Some("http://192.168.77.95:8430"),
            "other auth modes keep the closest address"
        );
        let lan_only = vec![(0, "http://192.168.77.95:8430".to_string(), InfraAuthMode::Oidc, false)];
        assert_eq!(
            pick_peer_endpoint(lan_only, InfraAuthMode::Oidc).map(|(u, _)| u).as_deref(),
            Some("http://192.168.77.95:8430"),
            "still reported (token then refused) rather than hiding the peer"
        );
    }

    #[test]
    fn peer_proxy_path_rejects_traversal_and_backslashes() {
        assert!(validate_peer_proxy_path("/api/v1/agents/agt-1/queue/q_123").is_ok());
        assert!(validate_peer_proxy_path("/api/v1/agents?local_only=true").is_ok());
        assert!(validate_peer_proxy_path("/api/v1/agents/agt-1/queue/..").is_err());
        assert!(validate_peer_proxy_path("/api/v1/agents/agt-1/queue/../../secrets").is_err());
        assert!(validate_peer_proxy_path("/api/v1/agents/agt-1/queue/q\\..\\x").is_err());
        assert!(validate_peer_proxy_path("//evil.example/api").is_err());
        assert!(validate_peer_proxy_path("/api/v1/agents/%2e%2e/secrets").is_err());
        assert!(validate_peer_proxy_path("relative/path").is_err());
    }

    #[tokio::test]
    async fn send_peer_request_fails_closed_for_insecure_oidc_peer_and_metadata_urls() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-r6-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let client = crate::net_security::build_lan_http_client(Duration::from_secs(2), false).unwrap();

        let insecure_oidc_peer = PeerDaemon {
            infra_id: "homelab-plain".into(),
            infra_name: "HomelabPlain".into(),
            base_url: "http://192.168.1.50:8420".into(),
            hosts: vec!["192.168.1.50".into()],
            auth_mode: InfraAuthMode::Oidc,
            configured_auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: Some("https://accounts.google.com".into()),
        };
        let err = send_peer_request(
            &state,
            &insecure_oidc_peer,
            &client,
            reqwest::Method::GET,
            "http://192.168.1.50:8420/api/v1/agents",
            None,
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("insecure") || err.contains("refusing"),
            "expected fail-closed error, got: {err}"
        );

        let meta_err = send_peer_request(
            &state,
            &PeerDaemon {
                infra_id: "meta".into(),
                infra_name: "Meta".into(),
                base_url: "http://169.254.169.254".into(),
                hosts: vec![],
                auth_mode: InfraAuthMode::Disabled,
                configured_auth_mode: InfraAuthMode::Disabled,
                oidc_issuer: None,
            },
            &client,
            reqwest::Method::GET,
            "http://169.254.169.254/latest/meta-data",
            None,
        )
        .await
        .unwrap_err();
        assert!(meta_err.contains("blocked peer request URL"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Opt-in check on a machine that is on a tailnet: `MD_EXPECT_TAILSCALE=1 cargo test ... -- --ignored`.
    #[test]
    #[ignore]
    fn detects_the_live_tailscale_tunnel() {
        if std::env::var_os("MD_EXPECT_TAILSCALE").is_none() {
            return;
        }
        let meshes = crate::net_routes::connected_meshes();
        assert!(
            meshes.iter().any(|m| m.product == crate::net_routes::MeshProduct::Tailscale),
            "Tailscale must be detected even without the tailscale CLI: {meshes:?}"
        );
        if let Ok(url) = std::env::var("MD_TAILSCALE_PEER_URL") {
            let rt = tokio::runtime::Runtime::new().unwrap();
            assert!(rt.block_on(is_secure_oidc_peer_transport(&url)), "{url} must be accepted as a secure OIDC transport");
        }
    }

    #[test]
    fn sessions_of_a_briefly_unreachable_peer_stay_listed_then_expire() {
        let t0 = Instant::now();
        let grace = Duration::from_secs(300);
        let known: HashSet<String> = ["homelab".to_string(), "pc".to_string()].into();
        let mut cache: HashMap<String, (Instant, Vec<&str>)> = HashMap::new();

        let fresh = HashMap::from([("homelab".to_string(), vec!["s1", "s2"]), ("pc".to_string(), vec!["p1"])]);
        let mut all = merge_with_last_known(fresh, &mut cache, t0, grace, &known);
        all.sort();
        assert_eq!(all, vec!["p1", "s1", "s2"]);

        // Just woke from sleep: nobody answers yet. The list must not empty out.
        let mut woke = merge_with_last_known(HashMap::new(), &mut cache, t0 + Duration::from_secs(5), grace, &known);
        woke.sort();
        assert_eq!(woke, vec!["p1", "s1", "s2"]);

        // Homelab answers again with s2 ended: the fresh answer wins, pc still from cache.
        let back = HashMap::from([("homelab".to_string(), vec!["s1"])]);
        let mut now_list = merge_with_last_known(back, &mut cache, t0 + Duration::from_secs(10), grace, &known);
        now_list.sort();
        assert_eq!(now_list, vec!["p1", "s1"]);

        // Past the grace period an unreachable peer's sessions are dropped.
        let later = merge_with_last_known(HashMap::new(), &mut cache, t0 + Duration::from_secs(10) + grace, grace, &known);
        assert!(later.is_empty(), "{later:?}");

        // A removed infra never lingers.
        let mut cache2: HashMap<String, (Instant, Vec<&str>)> = HashMap::new();
        merge_with_last_known(HashMap::from([("gone".to_string(), vec!["g1"])]), &mut cache2, t0, grace, &known);
        assert!(merge_with_last_known(HashMap::new(), &mut cache2, t0, grace, &known).is_empty());
    }

    #[test]
    fn swr_decision_returns_cached_triggers_bg_refresh_and_fetches_sync_on_expiry() {
        let t0 = Instant::now();
        let fresh = Duration::from_secs(5);
        let stale = Duration::from_secs(60);

        // Cold cache must fetch synchronously.
        assert_eq!(decide_swr(None, false, t0, fresh, stale), SwrDecision::FetchSync);

        // Fresh window serves cached immediately without spawning background work.
        assert_eq!(
            decide_swr(Some(t0), false, t0 + Duration::from_secs(2), fresh, stale),
            SwrDecision::ServeCached
        );

        // Stale window serves cached immediately AND kicks off one background refresh.
        assert_eq!(
            decide_swr(Some(t0), false, t0 + Duration::from_secs(10), fresh, stale),
            SwrDecision::ServeCachedAndRefresh
        );

        // While a refresh is already in flight, concurrent callers serve cached without duplicating.
        assert_eq!(
            decide_swr(Some(t0), true, t0 + Duration::from_secs(12), fresh, stale),
            SwrDecision::ServeCached
        );

        // Past stale TTL, fall back to synchronous fetch.
        assert_eq!(
            decide_swr(Some(t0), false, t0 + Duration::from_secs(61), fresh, stale),
            SwrDecision::FetchSync
        );
    }

    #[test]
    fn federated_cache_update_and_evict_reflect_remote_rename_immediately() {
        let now = chrono::Utc::now();
        let aid = format!("agt-fed-rename-{}", uuid::Uuid::now_v7().simple());
        let scope = format!("test-scope-{}", uuid::Uuid::now_v7().simple());
        let infra = format!("infra-{}", uuid::Uuid::now_v7().simple());
        let mut spec = AgentSessionSpec {
            entity_id: aid.clone(),
            name: "before-rename".into(),
            runtime: metrodeck_protocol::AgentRuntime::Agy,
            transport: Default::default(),
            role: "worker".into(),
            host_id: infra.clone(),
            infra_id: Some(infra.clone()),
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some(aid.clone()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            updated_at: now,
            created_at: Some(now),
        };
        {
            let mut swr = federated_agents_swr().lock().unwrap_or_else(|e| e.into_inner());
            swr.insert(
                scope.clone(),
                SwrSlot {
                    last_fetched: Instant::now(),
                    in_flight: false,
                    items: vec![spec.clone()],
                },
            );
        }
        {
            let mut cache = federated_agents_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(infra.clone(), (Instant::now(), vec![spec.clone()]));
        }

        spec.name = "after-rename".into();
        update_cached_federated_agent(&spec);

        {
            let swr = federated_agents_swr().lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(swr.get(&scope).unwrap().items[0].name, "after-rename");
        }
        {
            let cache = federated_agents_cache().lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(cache.get(&infra).unwrap().1[0].name, "after-rename");
        }

        evict_cached_federated_agent(&aid);
        {
            let mut swr = federated_agents_swr().lock().unwrap_or_else(|e| e.into_inner());
            assert!(swr.remove(&scope).unwrap().items.is_empty());
        }
        {
            let mut cache = federated_agents_cache().lock().unwrap_or_else(|e| e.into_inner());
            assert!(cache.remove(&infra).unwrap().1.is_empty());
        }
    }

    #[test]
    fn merge_peer_usage_summaries_collapses_same_account_and_merges_remote_spend() {
        use metrodeck_protocol::{
            AiProviderKind, ApiCostBarSummary, ApiSpendSegment, BillingMode, IntegrationStatus,
            IntegrationUsageSummary, UsageLimitWindow, UsageSummaryResponse,
        };
        let now = chrono::Utc::now();
        let make_sub = |id: &str, name: &str, provider: AiProviderKind, account: Option<&str>, pct: f64| {
            let win = UsageLimitWindow {
                label: "5h".into(),
                window_minutes: 300,
                used_pct: pct,
                remaining_pct: (100.0 - pct).max(0.0),
                used_tokens: 0,
                limit_tokens: None,
                used_requests: 0,
                resets_at: None,
                source: "live_api".into(),
            };
            IntegrationUsageSummary {
                integration_id: id.into(),
                name: name.into(),
                provider,
                account_label: account.map(String::from),
                status: IntegrationStatus::Connected,
                billing_mode: BillingMode::Subscription,
                plan_label: Some("Max 20x".into()),
                session_window: Some(win.clone()),
                weekly_window: None,
                windows: if pct > 0.0 { vec![win] } else { vec![] },
                period_spend_usd: 0.0,
                period_budget_usd: None,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                request_count: 0,
                last_updated_at: now,
            }
        };

        let local = UsageSummaryResponse {
            generated_at: now,
            subscriptions: vec![make_sub(
                "int_claude_local",
                "Claude Code",
                AiProviderKind::Anthropic,
                Some("alex@example.com (alex@example.com's Organization)"),
                0.0,
            )],
            api_integrations: vec![],
            api_cost_bar: ApiCostBarSummary {
                period_label: "Dec 2026".into(),
                period_start: now,
                total_spend_usd: 0.0,
                budget_usd: 100.0,
                remaining_budget_usd: 100.0,
                budget_used_pct: 0.0,
                segments: vec![],
            },
        };

        let remote_homelab = UsageSummaryResponse {
            generated_at: now,
            subscriptions: vec![
                // Same Anthropic account (normalized without org suffix), fresher live 34% quota
                make_sub(
                    "int_claude_hl",
                    "Claude Code",
                    AiProviderKind::Anthropic,
                    Some("alex@example.com"),
                    34.0,
                ),
                // Distinct Gemini account only on homelab
                make_sub(
                    "int_agy_hl",
                    "Gemini AGY",
                    AiProviderKind::Gemini,
                    Some("alex@gmail.com"),
                    18.0,
                ),
            ],
            api_integrations: vec![IntegrationUsageSummary {
                integration_id: "int_openai_api".into(),
                name: "OpenAI API".into(),
                provider: AiProviderKind::OpenAi,
                account_label: Some("org-prod".into()),
                status: IntegrationStatus::Connected,
                billing_mode: BillingMode::ApiKey,
                plan_label: None,
                session_window: None,
                weekly_window: None,
                windows: vec![],
                period_spend_usd: 4.5,
                period_budget_usd: None,
                input_tokens: 10_000,
                output_tokens: 2_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                request_count: 12,
                last_updated_at: now,
            }],
            api_cost_bar: ApiCostBarSummary {
                period_label: "Dec 2026".into(),
                period_start: now,
                total_spend_usd: 4.5,
                budget_usd: 100.0,
                remaining_budget_usd: 95.5,
                budget_used_pct: 4.5,
                segments: vec![ApiSpendSegment {
                    provider: AiProviderKind::OpenAi,
                    provider_key: "openai".into(),
                    label: "OpenAI".into(),
                    color: "#10A37F".into(),
                    spend_usd: 4.5,
                    share_of_spend_pct: 100.0,
                    share_of_budget_pct: 4.5,
                    input_tokens: 10_000,
                    output_tokens: 2_000,
                    request_count: 12,
                    integration_ids: vec!["int_openai_api".into()],
                }],
            },
        };

        let merged = merge_peer_usage_summaries(
            local,
            vec![("host-homelab".into(), "homelab".into(), remote_homelab)],
        );

        // Claude collapsed into 1 row with homelab's richer 34% window; Gemini added for homelab.
        assert_eq!(merged.subscriptions.len(), 2);
        assert_eq!(merged.subscriptions[0].integration_id, "int_claude_local");
        assert_eq!(merged.subscriptions[0].windows[0].used_pct, 34.0);
        assert_eq!(merged.subscriptions[1].integration_id, "host-homelab::int_agy_hl");
        assert_eq!(merged.subscriptions[1].windows[0].used_pct, 18.0);
        // Remote API cost bar segment merged cleanly
        assert_eq!(merged.api_cost_bar.total_spend_usd, 4.5);
        assert_eq!(merged.api_cost_bar.segments.len(), 1);
        assert_eq!(merged.api_cost_bar.segments[0].provider_key, "openai");
        assert_eq!(merged.api_cost_bar.segments[0].spend_usd, 4.5);
    }

    #[test]
    fn merge_peer_usage_with_last_known_retains_timed_out_peer_within_grace_and_drops_expired_or_removed() {
        use metrodeck_protocol::{ApiCostBarSummary, UsageSummaryResponse};

        let now_utc = chrono::Utc::now();
        let make_summary = |spend: f64| UsageSummaryResponse {
            generated_at: now_utc,
            subscriptions: vec![],
            api_integrations: vec![],
            api_cost_bar: ApiCostBarSummary {
                period_label: "Dec 2026".into(),
                period_start: now_utc,
                total_spend_usd: spend,
                budget_usd: 100.0,
                remaining_budget_usd: 100.0 - spend,
                budget_used_pct: spend,
                segments: vec![],
            },
        };

        let mut cache = HashMap::new();
        let t0 = Instant::now();
        let known: HashSet<String> = ["host-homelab".to_string()].into_iter().collect();

        // 1. Peer answers -> cached
        let round1 = merge_peer_usage_with_last_known(
            vec![("host-homelab".into(), "homelab".into(), make_summary(4.25))],
            &mut cache,
            t0,
            FEDERATED_USAGE_GRACE,
            &known,
        );
        assert_eq!(round1.len(), 1);
        assert_eq!(round1[0].2.api_cost_bar.total_spend_usd, 4.25);

        // 2. Peer times out 60s later -> cached summary retained within grace
        let round2 = merge_peer_usage_with_last_known(
            vec![],
            &mut cache,
            t0 + Duration::from_secs(60),
            FEDERATED_USAGE_GRACE,
            &known,
        );
        assert_eq!(round2.len(), 1);
        assert_eq!(round2[0].0, "host-homelab");
        assert_eq!(round2[0].2.api_cost_bar.total_spend_usd, 4.25);

        // 3. Peer removed from managed_infras -> evicted immediately
        let empty_known: HashSet<String> = HashSet::new();
        let round3 = merge_peer_usage_with_last_known(
            vec![],
            &mut cache,
            t0 + Duration::from_secs(90),
            FEDERATED_USAGE_GRACE,
            &empty_known,
        );
        assert!(round3.is_empty());

        // 4. Re-seed and expire beyond grace -> dropped
        let _ = merge_peer_usage_with_last_known(
            vec![("host-homelab".into(), "homelab".into(), make_summary(7.0))],
            &mut cache,
            t0,
            FEDERATED_USAGE_GRACE,
            &known,
        );
        let round4 = merge_peer_usage_with_last_known(
            vec![],
            &mut cache,
            t0 + FEDERATED_USAGE_GRACE + Duration::from_secs(1),
            FEDERATED_USAGE_GRACE,
            &known,
        );
        assert!(round4.is_empty());
    }

    #[test]
    fn jwt_expires_within_secs_detects_expiring_and_valid_tokens() {
        use base64::Engine as _;
        let make_jwt = |exp: i64| {
            let hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
            let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(format!(r#"{{"exp":{exp}}}"#));
            format!("{hdr}.{pay}.sig")
        };
        let now = chrono::Utc::now().timestamp();
        assert!(jwt_expires_within_secs(&make_jwt(now - 10), 120));
        assert!(jwt_expires_within_secs(&make_jwt(now + 60), 120));
        assert!(!jwt_expires_within_secs(&make_jwt(now + 1800), 120));
        assert!(!jwt_expires_within_secs("not-a-jwt", 120));
    }

    #[test]
    fn record_remote_session_route_allows_rebind_when_old_infra_was_deleted() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-rebind-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let agent_id = format!("agt-rebind-{}", uuid::Uuid::now_v7().simple());

        let old_peer = PeerDaemon {
            infra_id: "legacy-192-id".into(),
            infra_name: "192".into(),
            base_url: "http://100.86.10.5:8420".into(),
            hosts: vec!["100.86.10.5".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        let canonical_peer = PeerDaemon {
            infra_id: "host-homelab-canonical".into(),
            infra_name: "homelab".into(),
            base_url: "http://100.86.10.5:8420".into(),
            hosts: vec!["100.86.10.5".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };

        assert!(record_remote_session_route_checked(&state, &agent_id, &old_peer));
        // Since `legacy-192-id` is NOT in `managed_infras`, rebinding to canonical succeeds!
        assert!(record_remote_session_route_checked(&state, &agent_id, &canonical_peer));
        assert_eq!(
            cached_remote_session_route(&agent_id).unwrap().infra_id,
            "host-homelab-canonical"
        );
        forget_remote_session_route(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn offline_peer_backoff_steps_and_swr_guard_resets_in_flight_on_drop() {
        assert_eq!(offline_peer_backoff(0), Duration::from_secs(4));
        assert_eq!(offline_peer_backoff(1), Duration::from_secs(4));
        assert_eq!(offline_peer_backoff(2), Duration::from_secs(10));
        assert_eq!(offline_peer_backoff(3), Duration::from_secs(30));
        assert_eq!(offline_peer_backoff(4), Duration::from_secs(60));
        assert_eq!(offline_peer_backoff(10), Duration::from_secs(60));

        // SwrInFlightGuard must clear `in_flight` even if dropped without calling commit()
        let key = format!("swr-drop-{}", uuid::Uuid::now_v7().simple());
        {
            let mut swr = federated_projects_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            swr.insert(
                key.clone(),
                SwrSlot {
                    last_fetched: Instant::now(),
                    in_flight: true,
                    items: Vec::new(),
                },
            );
        }
        {
            let _guard = SwrInFlightGuard::new(federated_projects_swr(), key.clone());
            // dropped without commit()
        }
        let mut swr = federated_projects_swr()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let slot = swr.remove(&key).expect("slot should still exist");
        assert!(!slot.in_flight, "SwrInFlightGuard drop must clear in_flight");
    }

    #[tokio::test]
    async fn per_infra_swr_discovery_returns_cached_immediately_without_blocking_on_expired_offline_peer() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-swr-disc-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let now = chrono::Utc::now();

        let online_id = format!("peer-online-{}", uuid::Uuid::now_v7().simple());
        let offline_id = format!("peer-offline-{}", uuid::Uuid::now_v7().simple());

        let online_spec = ManagedInfraSpec {
            id: online_id.clone(),
            name: "OnlinePeer".into(),
            mode: metrodeck_protocol::ManagedInfraMode::ControlPlane,
            endpoint: "http://192.0.2.10:8420".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: metrodeck_protocol::HealthState::Healthy,
            version: None,
            last_seen_at: None,
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        let mut offline_spec = online_spec.clone();
        offline_spec.id = offline_id.clone();
        offline_spec.name = "OfflinePeer".into();
        offline_spec.endpoint = "http://192.0.2.20:8420".into();

        state.store.upsert_managed_infra(online_spec.clone()).unwrap();
        state.store.upsert_managed_infra(offline_spec.clone()).unwrap();

        let online_key = infra_probe_cache_key(&online_spec);
        let offline_key = infra_probe_cache_key(&offline_spec);
        let online_peer = PeerDaemon {
            infra_id: online_id.clone(),
            infra_name: "OnlinePeer".into(),
            base_url: "http://192.0.2.10:8420".into(),
            hosts: vec!["192.0.2.10".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };

        // Seed PEER_CACHE: online peer is fresh; offline peer is EXPIRED past 25s backoff!
        {
            let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(
                online_key.clone(),
                CachedPeerEntry {
                    checked_at: Instant::now(),
                    peer: Some(online_peer),
                    consecutive_failures: 0,
                    probing: false,
                },
            );
            cache.insert(
                offline_key.clone(),
                CachedPeerEntry {
                    checked_at: Instant::now()
                        .checked_sub(Duration::from_secs(60))
                        .unwrap_or_else(Instant::now),
                    peer: None,
                    consecutive_failures: 1,
                    probing: false,
                },
            );
        }

        // Calling discover_peer_daemons must return immediately with OnlinePeer without blocking
        // on OfflinePeer's 1.5s probe!
        let start = Instant::now();
        let peers = discover_peer_daemons(&state).await;
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(250),
            "per-infra SWR discovery must return immediately, took {elapsed:?}"
        );
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].infra_id, online_id);

        // Clean up test keys from shared PEER_CACHE
        invalidate_peer_cache();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn pinned_mesh_client_respects_caller_timeout() {
        use axum::{routing::get, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "too-late"
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tr = ValidatedOidcTransport::PinnedMesh {
            product: crate::net_routes::MeshProduct::Tailscale,
            host: "slow-node.tail.ts.net".into(),
            addrs: vec![addr],
        };
        let client = build_pinned_oidc_client(&tr, Duration::from_millis(300))
            .expect("pinned mesh client should build");

        let start = Instant::now();
        let res = client
            .get(format!("http://slow-node.tail.ts.net:{}/slow", addr.port()))
            .send()
            .await;
        let elapsed = start.elapsed();

        assert!(res.is_err(), "pinned client must time out on slow server");
        assert!(
            elapsed < Duration::from_secs(2),
            "caller 300ms timeout must be respected on PinnedMesh (took {elapsed:?})"
        );

        server.abort();
    }

    #[test]
    fn peer_relay_backoff_progresses_and_resets_after_healthy_stream() {
        let t0 = Instant::now();
        let b1 = PeerRelayBackoff::record_outcome(None, PeerRelayOutcome::failed(), t0);
        assert_eq!(b1.delay, Duration::from_secs(3));
        let b2 = PeerRelayBackoff::record_outcome(Some(b1), PeerRelayOutcome::failed(), t0);
        assert_eq!(b2.delay, Duration::from_secs(10));
        let b3 = PeerRelayBackoff::record_outcome(Some(b2), PeerRelayOutcome::failed(), t0);
        assert_eq!(b3.delay, Duration::from_secs(30));
        let b4 = PeerRelayBackoff::record_outcome(Some(b3), PeerRelayOutcome::failed(), t0);
        assert_eq!(b4.delay, Duration::from_secs(60));
        let b5 = PeerRelayBackoff::record_outcome(Some(b4), PeerRelayOutcome::failed(), t0);
        assert_eq!(b5.delay, Duration::from_secs(60));

        // Reset after delivering >= 1 event
        let healthy_ev = PeerRelayBackoff::record_outcome(
            Some(b5),
            PeerRelayOutcome {
                delivered_events: 1,
                connected_duration: Duration::from_secs(2),
            },
            t0,
        );
        assert_eq!(healthy_ev.delay, Duration::from_secs(3));
        assert_eq!(healthy_ev.consecutive_failures, 0);

        // Next failure restarts at 3s -> 10s
        let after_reset =
            PeerRelayBackoff::record_outcome(Some(healthy_ev), PeerRelayOutcome::failed(), t0);
        assert_eq!(after_reset.delay, Duration::from_secs(3));
        let second_after_reset =
            PeerRelayBackoff::record_outcome(Some(after_reset), PeerRelayOutcome::failed(), t0);
        assert_eq!(second_after_reset.delay, Duration::from_secs(10));

        // Reset after lasting >= 30s even with zero events
        let healthy_dur = PeerRelayBackoff::record_outcome(
            Some(b5),
            PeerRelayOutcome {
                delivered_events: 0,
                connected_duration: Duration::from_secs(30),
            },
            t0,
        );
        assert_eq!(healthy_dur.delay, Duration::from_secs(3));
        assert_eq!(healthy_dur.consecutive_failures, 0);
    }

    #[test]
    fn peer_sse_byte_buffer_preserves_split_utf8_and_enforces_cap() {
        let mut buf = Vec::new();
        // Split a 3-byte UTF-8 em-dash ("—", 0xE2 0x80 0x94) and 4-byte character ("🚀") across chunks
        let full = "data: {\"text\":\"hello — world 🚀\"}\r\n".as_bytes();
        let mut collected = Vec::new();
        for b in full {
            let lines = drain_sse_lines_from_chunk(&mut buf, &[*b], MAX_PEER_SSE_LINE_BYTES)
                .expect("valid line under cap");
            collected.extend(lines);
        }
        assert_eq!(collected, vec!["data: {\"text\":\"hello — world 🚀\"}"]);
        assert!(buf.is_empty());

        // Exceeding max_line_bytes without a newline must fail closed and clear buffer.
        let mut capped_buf = Vec::new();
        assert!(drain_sse_lines_from_chunk(&mut capped_buf, &[b'a'; 16], 16).is_ok());
        assert!(
            drain_sse_lines_from_chunk(&mut capped_buf, &[b'b'], 16).is_err(),
            "line exceeding cap must error so relay closes the stream"
        );
        assert!(capped_buf.is_empty());
    }

    #[tokio::test]
    async fn peer_relay_does_not_pin_cursor_zero_on_healthz_failure_and_skips_401_retry_for_pairing() {
        use axum::{routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-relay-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            db_path: tmp.join("ae.db"),
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        // 1. Peer whose /healthz returns 500 must NOT insert cursor=0
        let stream_hits_1 = std::sync::Arc::new(AtomicUsize::new(0));
        let sh1 = std::sync::Arc::clone(&stream_hits_1);
        let listener1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port1 = listener1.local_addr().unwrap().port();
        let app1 = Router::new()
            .route("/healthz", get(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }))
            .route(
                "/api/v1/events/stream",
                get(move || {
                    let sh1 = std::sync::Arc::clone(&sh1);
                    async move {
                        sh1.fetch_add(1, Ordering::SeqCst);
                        axum::http::StatusCode::OK
                    }
                }),
            );
        let srv1 = tokio::spawn(async move {
            let _ = axum::serve(listener1, app1).await;
        });

        let cursors = std::sync::Arc::new(Mutex::new(HashMap::new()));
        let peer1 = PeerDaemon {
            infra_id: "peer-healthz-fail".into(),
            infra_name: "FailBox".into(),
            base_url: format!("http://127.0.0.1:{port1}"),
            hosts: vec![],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        let outcome1 =
            run_single_peer_sse_relay(state.clone(), peer1, std::sync::Arc::clone(&cursors)).await;
        assert!(!outcome1.was_healthy());
        assert!(
            !cursors.lock().unwrap().contains_key("peer-healthz-fail"),
            "failed /healthz must not pin cursor to 0"
        );
        assert_eq!(stream_hits_1.load(Ordering::SeqCst), 0);

        // 2. PairingToken peer returning 401 on /api/v1/events/stream must NOT retry 401
        let stream_hits_2 = std::sync::Arc::new(AtomicUsize::new(0));
        let sh2 = std::sync::Arc::clone(&stream_hits_2);
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let app2 = Router::new()
            .route("/healthz", get(|| async { Json(json!({ "ok": true, "latest_seq": 42 })) }))
            .route(
                "/api/v1/events/stream",
                get(move || {
                    let sh2 = std::sync::Arc::clone(&sh2);
                    async move {
                        sh2.fetch_add(1, Ordering::SeqCst);
                        axum::http::StatusCode::UNAUTHORIZED
                    }
                }),
            );
        let srv2 = tokio::spawn(async move {
            let _ = axum::serve(listener2, app2).await;
        });

        let peer2 = PeerDaemon {
            infra_id: "peer-pairing-401".into(),
            infra_name: "PairBox".into(),
            base_url: format!("http://127.0.0.1:{port2}"),
            hosts: vec![],
            auth_mode: InfraAuthMode::PairingToken,
            configured_auth_mode: InfraAuthMode::PairingToken,
            oidc_issuer: None,
        };
        let outcome2 =
            run_single_peer_sse_relay(state.clone(), peer2, std::sync::Arc::clone(&cursors)).await;
        assert!(!outcome2.was_healthy());
        assert_eq!(cursors.lock().unwrap().get("peer-pairing-401").copied(), Some(42));
        assert_eq!(
            stream_hits_2.load(Ordering::SeqCst),
            1,
            "PairingToken peer must not retry 401"
        );

        srv1.abort();
        srv2.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn sync_peer_probe_result_persists_live_version_emits_health_events_and_overlays_api_list() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-ver-sync-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            db_path: tmp.join("ae.db"),
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        let now = chrono::Utc::now();
        let infra_id = format!("homelab-ver-{}", uuid::Uuid::now_v7().simple());
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert("update_state".into(), "updating".into());
        metadata.insert("update_started_at".into(), now.to_rfc3339());
        let spec = ManagedInfraSpec {
            id: infra_id.clone(),
            name: "homelab".into(),
            mode: metrodeck_protocol::ManagedInfraMode::ControlPlane,
            endpoint: "http://100.86.10.5:8420".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["tmux".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.3.11".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata,
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(spec.clone()).unwrap();

        // 1. Peer briefly goes offline during restart -> persists Offline + emits infra.health_changed
        sync_peer_probe_result_to_store(&state, &infra_id, Some(true), false, None);
        let after_down = state.store.get_managed_infra(&infra_id).unwrap();
        assert_eq!(after_down.health, HealthState::Offline);

        // 2. Peer comes back online on v0.3.14 -> persists new version, clears update_state, emits reconnect SSE
        record_peer_reported_version(&infra_id, "0.3.14");
        sync_peer_probe_result_to_store(&state, &infra_id, Some(false), true, Some("0.3.14"));
        let after_up = state.store.get_managed_infra(&infra_id).unwrap();
        assert_eq!(after_up.health, HealthState::Healthy);
        assert_eq!(after_up.version.as_deref(), Some("0.3.14"));
        assert!(!after_up.metadata.contains_key("update_state"));

        let (events, _, _) = state.store.list_events_after(0, 50).unwrap();
        let health_events: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == "infra.health_changed")
            .collect();
        assert_eq!(health_events.len(), 2);
        assert_eq!(health_events[0].payload["health"].as_str(), Some("offline"));
        assert_eq!(health_events[1].payload["health"].as_str(), Some("healthy"));
        assert_eq!(health_events[1].payload["version"].as_str(), Some("0.3.14"));
        assert_eq!(health_events[1].payload["peer_reconnected"].as_bool(), Some(true));

        // 3. Even if SQLite still had an older version/health, api_list_infras overlays live PEER_CACHE + version
        let mut stale = after_up.clone();
        stale.version = Some("0.3.11".into());
        stale.health = HealthState::Healthy;
        state.store.update_managed_infra_if_exists(stale).unwrap();
        let cache_key = infra_probe_cache_key(&spec);
        PeerProbeGuard::new(cache_key).commit(None);
        let axum::Json(list_json) = crate::infra_registry::api_list_infras(axum::extract::State(state))
            .await
            .unwrap();
        let listed = list_json["infras"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"].as_str() == Some(infra_id.as_str()))
            .unwrap();
        assert_eq!(listed["version"].as_str(), Some("0.3.14"));
        assert_eq!(listed["health"].as_str(), Some("offline"));

        invalidate_peer_cache_for_infra(&infra_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn sync_peer_probe_preserves_active_download_phase_and_upgrades_to_restarting_across_restart() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-upd-phase-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            db_path: tmp.join("ae.db"),
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        let started = chrono::Utc::now() - chrono::Duration::seconds(35);
        let infra_id = format!("homelab-upd-{}", uuid::Uuid::now_v7().simple());
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert("update_state".into(), "downloading".into());
        metadata.insert("update_started_at".into(), started.to_rfc3339());
        let spec = ManagedInfraSpec {
            id: infra_id.clone(),
            name: "homelab".into(),
            mode: metrodeck_protocol::ManagedInfraMode::ControlPlane,
            endpoint: "http://100.86.10.5:8420".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["tmux".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.3.17".into()),
            last_seen_at: Some(started),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata,
            created_at: started,
            updated_at: started,
        };
        state.store.upsert_managed_infra(spec).unwrap();

        // 1. Still continuously online on old version 35s into download -> must NOT prematurely wipe `downloading`.
        sync_peer_probe_result_to_store(&state, &infra_id, Some(true), true, Some("0.3.17"));
        let during_dl = state.store.get_managed_infra(&infra_id).unwrap();
        assert_eq!(
            during_dl.metadata.get("update_state").map(String::as_str),
            Some("downloading")
        );

        // 2. Peer drops offline to restart -> preserves active update signal as `restarting`.
        sync_peer_probe_result_to_store(&state, &infra_id, Some(true), false, None);
        let during_restart = state.store.get_managed_infra(&infra_id).unwrap();
        assert_eq!(during_restart.health, HealthState::Offline);
        assert_eq!(
            during_restart.metadata.get("update_state").map(String::as_str),
            Some("restarting")
        );

        // 3. Peer reconnects on new version -> clears `update_state` cleanly.
        sync_peer_probe_result_to_store(&state, &infra_id, Some(false), true, Some("0.3.18"));
        let after_restart = state.store.get_managed_infra(&infra_id).unwrap();
        assert_eq!(after_restart.health, HealthState::Healthy);
        assert_eq!(after_restart.version.as_deref(), Some("0.3.18"));
        assert!(!after_restart.metadata.contains_key("update_state"));

        invalidate_peer_cache_for_infra(&infra_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn live_peer_snapshot_prefers_freshest_entry_over_stale_endpoint_key() {
        let id = format!("stale-key-peer-{}", uuid::Uuid::now_v7());
        let peer = PeerDaemon {
            infra_id: id.clone(),
            infra_name: "Peer".into(),
            base_url: "http://192.0.2.30:8420".into(),
            hosts: vec!["192.0.2.30".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        {
            let mut cache = peer_cache().lock().unwrap_or_else(|e| e.into_inner());
            // Left over from before the infra's endpoint list changed: an old failure.
            cache.insert(
                format!("{id}|http://192.0.2.30:8430"),
                CachedPeerEntry {
                    checked_at: Instant::now()
                        .checked_sub(Duration::from_secs(600))
                        .unwrap_or_else(Instant::now),
                    peer: None,
                    consecutive_failures: 5,
                    probing: false,
                },
            );
            cache.insert(
                format!("{id}|http://192.0.2.30:8430,http://192.0.2.30:8420"),
                CachedPeerEntry {
                    checked_at: Instant::now(),
                    peer: Some(peer),
                    consecutive_failures: 0,
                    probing: false,
                },
            );
        }
        for _ in 0..20 {
            assert_eq!(live_peer_cache_snapshot(&id).0, Some(true));
        }
        invalidate_peer_cache_for_infra(&id);
    }

    #[test]
    fn federated_approval_cache_upsert_patches_swr_and_fallback_immediately() {
        let now = chrono::Utc::now();
        let unique = uuid::Uuid::now_v7().simple().to_string();
        let infra_id = format!("homelab-appr-swr-{unique}");
        let scope_all = format!("scope-{unique}::pending=false");
        let scope_pending = format!("scope-{unique}::pending=true");

        let make_question = |id: &str, status: metrodeck_protocol::ApprovalStatus| ApprovalItem {
            id: id.into(),
            kind: metrodeck_protocol::ApprovalKind::UserQuestion,
            title: "Which approach?".into(),
            summary: "Pick one".into(),
            status,
            requester_entity_id: Some("agt_test".into()),
            project_id: Some("proj_1".into()),
            target: Some("agt_test".into()),
            preview: json!({ "question": "Which approach?", "options": ["A", "B"] }),
            on_approve_action: None,
            decision_note: None,
            decided_by: None,
            execution_result: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
        };

        let existing_id = format!("apr_existing_{unique}");
        let new_id = format!("apr_new_{unique}");
        let existing_item = make_question(&existing_id, metrodeck_protocol::ApprovalStatus::Pending);

        // Seed fresh SWR slots & fallback cache before a new question arrives over SSE relay.
        {
            let mut swr = federated_approvals_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            swr.insert(
                scope_all.clone(),
                SwrSlot {
                    last_fetched: Instant::now(),
                    in_flight: false,
                    items: vec![existing_item.clone()],
                },
            );
            swr.insert(
                scope_pending.clone(),
                SwrSlot {
                    last_fetched: Instant::now(),
                    in_flight: false,
                    items: vec![existing_item.clone()],
                },
            );
        }
        {
            let mut fb = federated_approvals_fallback_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            fb.insert(
                format!("{infra_id}::false"),
                (vec![existing_item.clone()], Instant::now()),
            );
            fb.insert(
                format!("{infra_id}::true"),
                (vec![existing_item.clone()], Instant::now()),
            );
        }

        // 1. New pending question arrives over peer SSE relay -> immediately patched into SWR + fallback
        let new_pending = make_question(&new_id, metrodeck_protocol::ApprovalStatus::Pending);
        upsert_and_invalidate_federated_approval_cache(Some(&new_pending), Some(&infra_id));
        {
            let swr = federated_approvals_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert!(swr[&scope_all].items.iter().any(|a| a.id == new_id));
            assert!(swr[&scope_pending].items.iter().any(|a| a.id == new_id));
            assert!(
                swr[&scope_all].last_fetched.elapsed() >= FEDERATED_SWR_FRESH,
                "SWR freshness must be invalidated so next read triggers background revalidation"
            );
        }
        {
            let fb = federated_approvals_fallback_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert!(fb[&format!("{infra_id}::false")]
                .0
                .iter()
                .any(|a| a.id == new_id));
            assert!(fb[&format!("{infra_id}::true")]
                .0
                .iter()
                .any(|a| a.id == new_id));
        }

        // 2. Question is answered (terminal) -> updated in `pending=false`, removed from `pending=true`
        let resolved = make_question(&new_id, metrodeck_protocol::ApprovalStatus::Approved);
        upsert_and_invalidate_federated_approval_cache(Some(&resolved), Some(&infra_id));
        {
            let swr = federated_approvals_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert_eq!(
                swr[&scope_all]
                    .items
                    .iter()
                    .find(|a| a.id == new_id)
                    .map(|a| a.status),
                Some(metrodeck_protocol::ApprovalStatus::Approved)
            );
            assert!(
                !swr[&scope_pending].items.iter().any(|a| a.id == new_id),
                "terminal approval must be removed from pending_only SWR cache"
            );
        }

        // Clean up global static test keys.
        {
            let mut swr = federated_approvals_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            swr.remove(&scope_all);
            swr.remove(&scope_pending);
        }
        {
            let mut fb = federated_approvals_fallback_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            fb.remove(&format!("{infra_id}::false"));
            fb.remove(&format!("{infra_id}::true"));
        }
    }

    #[tokio::test]
    async fn fed_r8_h1_cross_peer_route_eviction_and_approval_cache_hijack_blocked() {
        let now = chrono::Utc::now();
        let unique = uuid::Uuid::now_v7().simple().to_string();
        let peer_a = PeerDaemon {
            infra_id: format!("peer-a-{unique}"),
            infra_name: "PeerA".into(),
            base_url: "http://100.86.10.1:8420".into(),
            hosts: vec!["100.86.10.1".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        let peer_b = PeerDaemon {
            infra_id: format!("peer-b-{unique}"),
            infra_name: "PeerB".into(),
            base_url: "http://100.86.10.2:8420".into(),
            hosts: vec!["100.86.10.2".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        let agent_id = format!("agt-owned-by-a-{unique}");
        record_remote_session_route(&agent_id, &peer_a);

        // Peer B MUST NOT be able to evict Peer A's route!
        assert!(!forget_remote_session_route_for_peer(&agent_id, &peer_b.infra_id));
        assert_eq!(
            cached_remote_session_route(&agent_id).unwrap().infra_id,
            peer_a.infra_id
        );
        // Peer A CAN evict its own route.
        assert!(forget_remote_session_route_for_peer(&agent_id, &peer_a.infra_id));
        assert!(cached_remote_session_route(&agent_id).is_none());

        // Cross-peer approval cache overwrite protection
        let appr_id = format!("apr-owned-by-a-{unique}");
        record_remote_approval_route(&appr_id, &peer_a);
        let scope_key = format!("hijack-scope-{unique}::pending=false");
        let item_a = ApprovalItem {
            id: appr_id.clone(),
            kind: metrodeck_protocol::ApprovalKind::UserQuestion,
            title: "Original A".into(),
            summary: "From A".into(),
            status: metrodeck_protocol::ApprovalStatus::Pending,
            requester_entity_id: None,
            project_id: None,
            target: None,
            preview: json!({}),
            on_approve_action: None,
            decision_note: None,
            decided_by: None,
            execution_result: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
        };
        {
            let mut swr = federated_approvals_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            swr.insert(
                scope_key.clone(),
                SwrSlot {
                    last_fetched: Instant::now(),
                    in_flight: false,
                    items: vec![item_a.clone()],
                },
            );
        }
        let mut forged_from_b = item_a;
        forged_from_b.title = "Hijacked By B".into();
        forged_from_b.status = metrodeck_protocol::ApprovalStatus::Approved;
        upsert_and_invalidate_federated_approval_cache(Some(&forged_from_b), Some(&peer_b.infra_id));
        {
            let mut swr = federated_approvals_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let slot = swr.remove(&scope_key).unwrap();
            assert_eq!(
                slot.items[0].title, "Original A",
                "Peer B must not overwrite Peer A's cached approval"
            );
            assert_eq!(slot.items[0].status, metrodeck_protocol::ApprovalStatus::Pending);
        }
    }

    #[tokio::test]
    async fn fed_r8_m1_peer_auth_scopes_verified_jwt_by_oidc_issuer() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-fed-r8-m1-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        // Construct a syntactically valid non-expired JWT (exp = year 2099) for a custom issuer
        use base64::Engine as _;
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"iss":"https://idp-a.example.com","sub":"u1","exp":4102444800}"#);
        let jwt_idp_a = format!("{header}.{payload}.sig");
        crate::auth::record_verified_oidc_jwt("https://idp-a.example.com", &jwt_idp_a);

        // Peer configured for a DIFFERENT issuer must NOT receive idp-a's JWT!
        let peer_other_idp = PeerDaemon {
            infra_id: "peer-idp-b".into(),
            infra_name: "PeerIdpB".into(),
            base_url: "https://peer-b.example.com".into(),
            hosts: vec!["peer-b.example.com".into()],
            auth_mode: InfraAuthMode::Oidc,
            configured_auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: Some("https://idp-b.example.com".into()),
        };
        let tok_other =
            resolve_peer_auth_token_with_verified_transport(&state, &peer_other_idp, false, true)
                .await;
        assert_ne!(
            tok_other.as_deref(),
            Some(jwt_idp_a.as_str()),
            "JWT from idp-a must NEVER be forwarded to a peer expecting idp-b"
        );

        // Peer configured for the SAME issuer DOES receive it.
        let peer_same_idp = PeerDaemon {
            oidc_issuer: Some("https://idp-a.example.com".into()),
            ..peer_other_idp
        };
        let tok_same =
            resolve_peer_auth_token_with_verified_transport(&state, &peer_same_idp, false, true)
                .await;
        assert_eq!(tok_same.as_deref(), Some(jwt_idp_a.as_str()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn fed_r8_h2_read_bounded_json_rejects_oversized_body() {
        use axum::{routing::get, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/big",
            get(|| async {
                let big = "a".repeat(2048);
                format!(r#"{{"data":"{big}"}}"#)
            }),
        );
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let resp = client.get(format!("http://{addr}/big")).send().await.unwrap();
        let err = read_bounded_json::<Value>(resp, 512).await.unwrap_err();
        assert!(err.contains("exceed") || err.contains("too large"), "got: {err}");

        let resp2 = client.get(format!("http://{addr}/big")).send().await.unwrap();
        let ok = read_bounded_json::<Value>(resp2, 8192).await.unwrap();
        assert_eq!(ok["data"].as_str().unwrap().len(), 2048);

        srv.abort();
    }

    #[test]
    fn upsert_cached_federated_agent_prevents_new_session_from_disappearing_on_stale_swr() {
        let now = chrono::Utc::now();
        let peer_a = PeerDaemon {
            infra_id: "peer-upsert-a".into(),
            infra_name: "PeerA".into(),
            base_url: "http://127.0.0.1:18421".into(),
            hosts: vec!["127.0.0.1".into()],
            auth_mode: InfraAuthMode::Disabled,
            configured_auth_mode: InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        let peer_b = PeerDaemon {
            infra_id: "peer-upsert-b".into(),
            infra_name: "PeerB".into(),
            ..peer_a.clone()
        };
        let mk_spec = |id: &str, name: &str, infra: &str| AgentSessionSpec {
            entity_id: id.into(),
            name: name.into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Tmux,
            role: "worker".into(),
            host_id: infra.into(),
            infra_id: Some(infra.into()),
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-1".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some(id.into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(now),
            updated_at: now,
        };

        let existing = mk_spec("agt-existing-1", "Existing", "peer-upsert-a");
        let newly_spawned = mk_spec("agt-fresh-1", "FreshClaude", "peer-upsert-a");
        let scope_key = format!("test-scope-upsert-{}", uuid::Uuid::now_v7().simple());

        record_remote_session_route(&newly_spawned.entity_id, &peer_a);
        {
            let mut swr = federated_agents_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            swr.insert(
                scope_key.clone(),
                SwrSlot {
                    last_fetched: Instant::now(),
                    in_flight: false,
                    items: vec![existing.clone()],
                },
            );
        }
        {
            let mut cache = federated_agents_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.insert("peer-upsert-a".into(), (Instant::now(), vec![existing.clone()]));
        }

        upsert_cached_federated_agent(&newly_spawned, &peer_a.infra_id);

        // Both SWR and fallback cache immediately include the newly spawned session
        {
            let swr = federated_agents_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let slot = swr.get(&scope_key).unwrap();
            assert!(
                slot.items.iter().any(|a| a.entity_id == "agt-fresh-1"),
                "SWR slot must contain newly spawned agent immediately"
            );
            assert!(
                slot.last_fetched.elapsed() >= FEDERATED_SWR_FRESH,
                "SWR slot must be marked stale for background refresh"
            );
        }
        {
            let cache = federated_agents_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (_, list) = cache.get("peer-upsert-a").unwrap();
            assert!(
                list.iter().any(|a| a.entity_id == "agt-fresh-1"),
                "fallback cache must contain newly spawned agent immediately"
            );
        }

        // Cross-peer overwrite guard: Peer B cannot spoof Peer A's newly spawned agent
        let forged = mk_spec("agt-fresh-1", "Hijacked", "peer-upsert-b");
        upsert_cached_federated_agent(&forged, &peer_b.infra_id);
        {
            let mut swr = federated_agents_swr()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let slot = swr.remove(&scope_key).unwrap();
            let found = slot.items.iter().find(|a| a.entity_id == "agt-fresh-1").unwrap();
            assert_eq!(found.name, "FreshClaude");
        }
        {
            let mut cache = federated_agents_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.remove("peer-upsert-a");
            cache.remove("peer-upsert-b");
        }
    }
}
