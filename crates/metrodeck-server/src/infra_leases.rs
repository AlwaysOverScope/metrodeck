//! Per-Infra Rotating Auth & Multi-Vault Secret Broker.
//!
//! Architecture:
//! - Only the trusted control-plane daemon (e.g. Homelab) holds upstream vault credentials
//!   (Bitwarden/Vaultwarden, 1Password, HashiCorp Vault/OpenBao, Infisical, Local/E2EE Vault, HostEnv).
//! - Each managed infra / station receives its own isolated rotating token family:
//!   - Short-lived bearer access token (`mdk_iat_...`, default 15 min TTL, held in memory)
//!   - Single-use rotating refresh token (`mdk_irt_...`, default 7 day TTL)
//! - Only SHA-256 hashes are persisted in SQLite (`infra_token_families`, `infra_refresh_tokens`).
//! - **Reuse Detection**: If a previously-rotated refresh token is ever replayed, the entire token
//!   family (including its currently-active access & refresh tokens) is atomically locked as
//!   `compromised_reuse_detected`, logged to `infra_lease_audit_log`, and broadcast as a live event.

use std::path::PathBuf;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use metrodeck_protocol::{
    BrokeredSecretResolveRequest, BrokeredSecretResolveResponse, InfraLeaseAuditAction,
    InfraTokenFamilyInfo, IssueInfraLeaseRequest, IssueInfraLeaseResponse, ProjectSecretSpec,
    RevokeInfraLeaseRequest, RevokeInfraLeaseResponse, RotateInfraLeaseRequest,
    RotateInfraLeaseResponse,
};
use metrodeck_store::RotateRefreshOutcome;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{Mutex, RwLock};

use crate::state::AppState;

const DEFAULT_ACCESS_TTL_SECS: u64 = 900; // 15 minutes
const MIN_ACCESS_TTL_SECS: u64 = 60;
const MAX_ACCESS_TTL_SECS: u64 = 86_400; // 24 hours

const DEFAULT_REFRESH_TTL_SECS: u64 = 604_800; // 7 days
const MIN_REFRESH_TTL_SECS: u64 = 300;
const MAX_REFRESH_TTL_SECS: u64 = 7_776_000; // 90 days

const ACCESS_TOKEN_PREFIX: &str = "mdk_iat_";
const REFRESH_TOKEN_PREFIX: &str = "mdk_irt_";

fn generate_random_token(prefix: &str) -> Result<String, String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    rng.fill(&mut bytes)
        .map_err(|_| "OS CSPRNG failed to generate token bytes".to_string())?;
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

pub fn sha256_hex(input: &str) -> String {
    let d = digest(&SHA256, input.as_bytes());
    let mut out = String::with_capacity(d.as_ref().len() * 2);
    for b in d.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn extract_infra_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let tok = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))?
        .trim();
    if tok.is_empty() {
        None
    } else {
        Some(tok.to_string())
    }
}

fn authenticate_request_family(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<InfraTokenFamilyInfo, (StatusCode, Json<Value>)> {
    let Some(token) = extract_infra_bearer(headers) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Missing Authorization: Bearer mdk_iat_... infra access token"
            })),
        ));
    };
    if !token.starts_with(ACCESS_TOKEN_PREFIX) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Expected a per-infra access token (mdk_iat_...)"
            })),
        ));
    }
    let hash = sha256_hex(&token);
    match state.store.authenticate_infra_access_hash(&hash) {
        Ok(Some(family)) => Ok(family),
        Ok(None) => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Infra access token is invalid, expired, or revoked"
            })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("auth lookup failed: {e}") })),
        )),
    }
}

fn normalize_non_empty_list(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn secret_accessible_to_project(spec: &ProjectSecretSpec, project_id: &str) -> bool {
    if let Some(owner) = spec.owner_project_id.as_deref() {
        if owner == project_id {
            return true;
        }
    }
    if spec.shared_with_projects.iter().any(|p| p == project_id) {
        return true;
    }
    // Global shared secret (no owner and no explicit project restriction)
    spec.owner_project_id.is_none() && spec.shared_with_projects.is_empty()
}

/// Strict least-privilege policy evaluation for whether a per-infra token family
/// may resolve a given secret.
fn check_secret_policy(
    family: &InfraTokenFamilyInfo,
    spec: &ProjectSecretSpec,
    requested_project_id: Option<&str>,
) -> Result<(), String> {
    let has_read_scope = family
        .allowed_scopes
        .iter()
        .any(|s| s == "secrets:read" || s == "*");
    if !has_read_scope {
        return Err("Infra lease does not grant 'secrets:read' scope".to_string());
    }

    if spec.require_approval {
        return Err(format!(
            "Secret '{}' requires interactive operator approval and cannot be pulled autonomously",
            spec.name
        ));
    }

    if let Some(target_infra) = spec
        .target_infra_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if target_infra != family.infra_id {
            return Err(format!(
                "Secret '{}' is pinned to infra '{}' (denied for '{}')",
                spec.name, target_infra, family.infra_id
            ));
        }
    }

    if let Some(req_proj) = requested_project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !family.allowed_project_ids.is_empty()
            && !family.allowed_project_ids.iter().any(|p| p == req_proj)
        {
            return Err(format!(
                "Infra lease '{}' is not scoped to project '{}'",
                family.infra_id, req_proj
            ));
        }
        if !secret_accessible_to_project(spec, req_proj) {
            return Err(format!(
                "Secret '{}' is not accessible to project '{}'",
                spec.name, req_proj
            ));
        }
    }

    if !family.allowed_secret_ids.is_empty() {
        if !family.allowed_secret_ids.iter().any(|id| id == &spec.id) {
            return Err(format!(
                "Secret '{}' ({}) is outside this infra lease's explicit allowed_secret_ids",
                spec.name, spec.id
            ));
        }
        return Ok(());
    }

    if !family.allowed_project_ids.is_empty() {
        let matches_allowed_project = family.allowed_project_ids.iter().any(|pid| {
            spec.owner_project_id.as_deref() == Some(pid.as_str())
                || spec.shared_with_projects.iter().any(|sp| sp == pid)
        });
        if !matches_allowed_project {
            return Err(format!(
                "Secret '{}' is outside this infra lease's allowed_project_ids",
                spec.name
            ));
        }
    }

    Ok(())
}

// =============================================================================
// Operator Management Endpoints (behind daemon operator auth)
// =============================================================================

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    pub infra_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/v1/infras/{id}/leases` — list all token families and recent audit events for one infra.
pub async fn api_list_infra_leases(
    State(state): State<AppState>,
    Path(infra_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let families = state
        .store
        .list_infra_token_families(Some(&infra_id))
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;
    let audit = state
        .store
        .list_infra_lease_audit(Some(&infra_id), 50)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;
    Ok(Json(json!({
        "ok": true,
        "infra_id": infra_id,
        "families": families,
        "audit": audit,
    })))
}

/// Shared internal helper to mint a new per-infra rotating token family.
/// Used by both `POST /api/v1/infras/{id}/leases` and automatic 1-click Station SSH provisioning.
pub fn issue_infra_lease_internal(
    state: &AppState,
    infra_id: &str,
    req: IssueInfraLeaseRequest,
) -> Result<IssueInfraLeaseResponse, String> {
    let infra_id_trimmed = infra_id.trim();
    if infra_id_trimmed.is_empty() {
        return Err("infra_id is required".to_string());
    }

    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("{infra_id_trimmed} lease"));

    let access_ttl_secs = req
        .access_ttl_secs
        .unwrap_or(DEFAULT_ACCESS_TTL_SECS)
        .clamp(MIN_ACCESS_TTL_SECS, MAX_ACCESS_TTL_SECS);
    let refresh_ttl_secs = req
        .refresh_ttl_secs
        .unwrap_or(DEFAULT_REFRESH_TTL_SECS)
        .clamp(MIN_REFRESH_TTL_SECS, MAX_REFRESH_TTL_SECS)
        .max(access_ttl_secs);

    let allowed_project_ids = normalize_non_empty_list(req.allowed_project_ids);
    let allowed_secret_ids = normalize_non_empty_list(req.allowed_secret_ids);
    let mut allowed_scopes = normalize_non_empty_list(req.allowed_scopes);
    if allowed_scopes.is_empty() {
        allowed_scopes.push("secrets:read".to_string());
    }

    let access_token = generate_random_token(ACCESS_TOKEN_PREFIX)?;
    let refresh_token = generate_random_token(REFRESH_TOKEN_PREFIX)?;

    let access_hash = sha256_hex(&access_token);
    let refresh_hash = sha256_hex(&refresh_token);

    let family = state
        .store
        .create_infra_token_family(
            infra_id_trimmed,
            &label,
            &access_hash,
            &refresh_hash,
            &allowed_project_ids,
            &allowed_secret_ids,
            &allowed_scopes,
            access_ttl_secs,
            refresh_ttl_secs,
        )
        .map_err(|e| format!("failed to persist lease: {e}"))?;

    Ok(IssueInfraLeaseResponse {
        ok: true,
        family,
        access_token,
        refresh_token,
    })
}

/// `POST /api/v1/infras/{id}/leases` — mint a new per-infra rotating token family.
/// Returns raw `access_token` + `refresh_token` ONCE; only SHA-256 hashes are persisted.
pub async fn api_issue_infra_lease(
    State(state): State<AppState>,
    Path(infra_id): Path<String>,
    Json(req): Json<IssueInfraLeaseRequest>,
) -> Result<Json<IssueInfraLeaseResponse>, (StatusCode, Json<Value>)> {
    if infra_id.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "infra_id is required" })),
        ));
    }
    issue_infra_lease_internal(&state, &infra_id, req)
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })
}

/// `POST /api/v1/infras/{id}/leases/revoke` — 1-click revoke a specific family or all active leases for an infra.
pub async fn api_revoke_infra_leases(
    State(state): State<AppState>,
    Path(infra_id): Path<String>,
    Json(req): Json<RevokeInfraLeaseRequest>,
) -> Result<Json<RevokeInfraLeaseResponse>, (StatusCode, Json<Value>)> {
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Revoked by operator");
    let (revoked_count, families) = state
        .store
        .revoke_infra_leases(&infra_id, req.family_id.as_deref(), reason)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;

    Ok(Json(RevokeInfraLeaseResponse {
        ok: true,
        infra_id,
        revoked_count,
        families,
    }))
}

/// `GET /api/v1/infra-leases/audit` — global security audit trail across all infras.
pub async fn api_list_global_lease_audit(
    State(state): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let events = state
        .store
        .list_infra_lease_audit(q.infra_id.as_deref(), q.limit.unwrap_or(100))
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;
    Ok(Json(json!({
        "ok": true,
        "audit": events,
    })))
}

// =============================================================================
// Infra Self-Authenticated Endpoints (mdk_irt_... / mdk_iat_...)
// =============================================================================

/// `POST /api/v1/infra-leases/rotate` — exchange a single-use refresh token (`mdk_irt_...`)
/// for a brand-new `(access_token, refresh_token)` pair.
///
/// Replaying any previously-spent refresh token triggers **reuse detection** and locks the
/// entire token family immediately!
pub async fn api_rotate_infra_lease(
    State(state): State<AppState>,
    Json(req): Json<RotateInfraLeaseRequest>,
) -> Result<Json<RotateInfraLeaseResponse>, (StatusCode, Json<Value>)> {
    let presented = req.refresh_token.trim();
    if !presented.starts_with(REFRESH_TOKEN_PREFIX) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Invalid refresh token format (expected mdk_irt_...)"
            })),
        ));
    }

    let new_access = generate_random_token(ACCESS_TOKEN_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let new_refresh = generate_random_token(REFRESH_TOKEN_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

    let presented_hash = sha256_hex(presented);
    let new_access_hash = sha256_hex(&new_access);
    let new_refresh_hash = sha256_hex(&new_refresh);

    match state
        .store
        .rotate_infra_refresh_token(&presented_hash, &new_access_hash, &new_refresh_hash)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })? {
        RotateRefreshOutcome::Rotated(family) => Ok(Json(RotateInfraLeaseResponse {
            ok: true,
            family,
            access_token: new_access,
            refresh_token: new_refresh,
        })),
        RotateRefreshOutcome::ReuseDetected { family } => {
            tracing::warn!(
                infra_id = %family.infra_id,
                family_id = %family.family_id,
                "SECURITY ALERT: refresh token reuse detected; token family locked"
            );
            Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "reuse_detected": true,
                    "family_id": family.family_id,
                    "infra_id": family.infra_id,
                    "error": "Refresh token reuse detected — entire infra token family has been revoked. Issue a new lease from the control plane."
                })),
            ))
        }
        RotateRefreshOutcome::Revoked { family } => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "revoked": true,
                "family_id": family.family_id,
                "error": family.revoked_reason.unwrap_or_else(|| "Infra token family has been revoked".to_string())
            })),
        )),
        RotateRefreshOutcome::Expired { family_id, .. } => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "expired": true,
                "family_id": family_id,
                "error": "Infra refresh token has expired; issue a new lease from the control plane"
            })),
        )),
        RotateRefreshOutcome::Unknown => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Unknown infra refresh token"
            })),
        )),
    }
}

/// `GET /api/v1/infra-leases/whoami` — inspect the active infra token family authenticated by `mdk_iat_...`.
pub async fn api_infra_lease_whoami(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let family = authenticate_request_family(&state, &headers)?;
    Ok(Json(json!({
        "ok": true,
        "family": family,
    })))
}

/// `GET /api/v1/infra-leases/secrets` — list metadata of secrets permitted for this infra's lease.
pub async fn api_infra_lease_list_secrets(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let family = authenticate_request_family(&state, &headers)?;
    let all = state.store.list_project_secrets().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
    })?;
    let permitted: Vec<ProjectSecretSpec> = all
        .into_iter()
        .filter(|spec| check_secret_policy(&family, spec, None).is_ok())
        .collect();
    Ok(Json(json!({
        "ok": true,
        "infra_id": family.infra_id,
        "family_id": family.family_id,
        "secrets": permitted,
    })))
}

/// `POST /api/v1/infra-leases/secrets/resolve` — JIT resolve a permitted secret from ANY configured
/// upstream vault (Local/E2EE Vault, Bitwarden/Vaultwarden, 1Password, HashiCorp Vault/OpenBao,
/// Infisical, HostEnv) on behalf of an authenticated infra lease.
pub async fn api_infra_lease_resolve_secret(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BrokeredSecretResolveRequest>,
) -> Result<Json<BrokeredSecretResolveResponse>, (StatusCode, Json<Value>)> {
    let family = authenticate_request_family(&state, &headers)?;

    let all = state.store.list_project_secrets().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
    })?;

    let spec = if let Some(sid) = req
        .secret_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        all.into_iter().find(|s| s.id == sid)
    } else if let Some(sname) = req
        .secret_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        all.into_iter().find(|s| {
            s.name.eq_ignore_ascii_case(sname)
                || s.env_var_name
                    .as_deref()
                    .map(|e| e.eq_ignore_ascii_case(sname))
                    .unwrap_or(false)
        })
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "secret_id or secret_name is required" })),
        ));
    };

    let Some(spec) = spec else {
        let _ = state.store.append_infra_lease_audit(
            &family.infra_id,
            &family.family_id,
            InfraLeaseAuditAction::Denied,
            "Requested secret does not exist",
            req.secret_id.as_deref(),
        );
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Secret not found" })),
        ));
    };

    if let Err(reason) = check_secret_policy(&family, &spec, req.project_id.as_deref()) {
        let _ = state.store.append_infra_lease_audit(
            &family.infra_id,
            &family.family_id,
            InfraLeaseAuditAction::Denied,
            &reason,
            Some(&spec.id),
        );
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": reason })),
        ));
    }

    let value = crate::secrets::resolve_secret_value_local(&state, &spec)
        .await
        .map_err(|e| {
            let _ = state.store.append_infra_lease_audit(
                &family.infra_id,
                &family.family_id,
                InfraLeaseAuditAction::Denied,
                &format!("Vault resolution failed for '{}': {e}", spec.name),
                Some(&spec.id),
            );
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("Upstream vault resolution failed: {e}") })),
            )
        })?;

    let _ = state.store.append_infra_lease_audit(
        &family.infra_id,
        &family.family_id,
        InfraLeaseAuditAction::SecretResolved,
        &format!("Resolved '{}' from {:?}", spec.name, spec.source),
        Some(&spec.id),
    );

    Ok(Json(BrokeredSecretResolveResponse {
        ok: true,
        secret_id: spec.id,
        name: spec.name,
        kind: spec.kind,
        source: spec.source,
        value,
        access_expires_at: family
            .access_expires_at
            .unwrap_or_else(chrono::Utc::now),
        brokered_by_family_id: family.family_id,
    }))
}

// =============================================================================
// Remote Station Auto-Rotating Hub Lease Client (Unattended Reboot Safe)
// =============================================================================

/// Persisted on-disk bootstrap & rotating refresh state (`0600`).
/// NEVER stores the short-lived `access_token` (`mdk_iat_...`) — only the current
/// single-use `refresh_token` (`mdk_irt_...`) + control-plane `hub_url`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredHubLeaseFile {
    pub hub_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
    pub refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct ActiveAccessLease {
    access_token: String,
    access_expires_at: DateTime<Utc>,
    access_ttl_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubLeaseClientState {
    Unconfigured,
    PendingInitialRotation,
    Active,
    Revoked,
    CompromisedReuseDetected,
    TransientError,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubLeaseClientStatus {
    pub configured: bool,
    pub state: HubLeaseClientState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
    pub rotation_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rotated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Client-side auto-rotating lease manager embedded in every `metrodeck-daemon`.
///
/// - On a Control Plane (Homelab) without a parent hub lease, this stays `Unconfigured` and zero-cost.
/// - On any remote Station/VM enrolled with a Control Plane, this keeps the short-lived `mdk_iat_...`
///   strictly in RAM, atomically persists each newly-rotated `mdk_irt_...` (`0600` + `fsync` + `rename`),
///   auto-rotates in the background before expiry, survives unattended 3 AM reboots, and transparently
///   brokers secret resolution through the Control Plane!
pub struct HubLeaseClient {
    storage_path: PathBuf,
    fallback_home_path: Option<PathBuf>,
    http: Option<reqwest::Client>,
    rotate_lock: Mutex<()>,
    active_access: RwLock<Option<ActiveAccessLease>>,
    status: RwLock<HubLeaseClientStatus>,
}

impl HubLeaseClient {
    pub fn new(
        db_path: &std::path::Path,
        bootstrap_hub_url: Option<&str>,
        bootstrap_refresh_token: Option<&str>,
    ) -> Self {
        let base_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("data"));
        let storage_path = base_dir.join("vault").join("hub-lease.json");
        let fallback_home_path = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(".config").join("metrodeck").join("hub-lease.json"));

        // Security (SRV-R5-H3): Never fall back to bare `reqwest::Client::new()` without
        // redirect blocking and SSRF DNS guards.
        let http = crate::net_security::build_lan_http_client(Duration::from_secs(15), false).ok();

        let client = Self {
            storage_path,
            fallback_home_path,
            http,
            rotate_lock: Mutex::new(()),
            active_access: RwLock::new(None),
            status: RwLock::new(HubLeaseClientStatus {
                configured: false,
                state: HubLeaseClientState::Unconfigured,
                hub_url: None,
                infra_id: None,
                family_id: None,
                rotation_count: 0,
                access_expires_at: None,
                last_rotated_at: None,
                last_error: None,
            }),
        };

        // Load existing persisted lease (survives unattended reboots!) OR seed from CLI/env bootstrap.
        if let Some(existing) = client.load_stored_file() {
            if let Ok(mut st) = client.status.try_write() {
                st.configured = true;
                st.state = HubLeaseClientState::PendingInitialRotation;
                st.hub_url = Some(existing.hub_url);
                st.infra_id = existing.infra_id;
                st.family_id = existing.family_id;
            }
        } else if let (Some(url), Some(tok)) = (
            bootstrap_hub_url.map(str::trim).filter(|s| !s.is_empty()),
            bootstrap_refresh_token
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            let initial = StoredHubLeaseFile {
                hub_url: url.trim_end_matches('/').to_string(),
                infra_id: None,
                family_id: None,
                refresh_token: tok.to_string(),
                updated_at: Some(Utc::now()),
            };
            if let Err(e) = client.save_stored_file_atomic(&initial) {
                tracing::warn!(error = %e, "failed to persist bootstrap hub-lease.json");
            } else if let Ok(mut st) = client.status.try_write() {
                st.configured = true;
                st.state = HubLeaseClientState::PendingInitialRotation;
                st.hub_url = Some(initial.hub_url);
            }
        }

        client
    }

    pub async fn status(&self) -> HubLeaseClientStatus {
        self.status.read().await.clone()
    }

    pub async fn is_configured(&self) -> bool {
        self.status.read().await.configured
    }

    fn load_stored_file(&self) -> Option<StoredHubLeaseFile> {
        let try_read = |p: &std::path::Path| -> Option<StoredHubLeaseFile> {
            let raw = std::fs::read_to_string(p).ok()?;
            let parsed: StoredHubLeaseFile = serde_json::from_str(&raw).ok()?;
            if parsed.hub_url.trim().is_empty() || parsed.refresh_token.trim().is_empty() {
                return None;
            }
            Some(parsed)
        };
        if let Some(f) = try_read(&self.storage_path) {
            return Some(f);
        }
        if let Some(ref home_p) = self.fallback_home_path {
            if let Some(f) = try_read(home_p) {
                // Migrate/mirror into daemon's own vault dir so rotations stay atomic with this daemon
                let _ = self.save_stored_file_atomic(&f);
                return Some(f);
            }
        }
        None
    }

    fn save_stored_file_atomic(&self, file: &StoredHubLeaseFile) -> Result<(), String> {
        let serialized = serde_json::to_vec_pretty(file)
            .map_err(|e| format!("serialize hub-lease.json: {e}"))?;
        // Security (SRV-R6-L2): Delegate both primary and fallback writes to
        // `write_secret_file_atomic` (0600 before payload write, symlink rejection, fsync+rename).
        crate::net_security::write_secret_file_atomic(&self.storage_path, &serialized)?;
        // Keep ~/.config/metrodeck/hub-lease.json in sync if it already existed (avoid stale pre-rotation token!)
        if let Some(ref home_p) = self.fallback_home_path {
            if home_p != &self.storage_path && home_p.exists() {
                let _ = crate::net_security::write_secret_file_atomic(home_p, &serialized);
            }
        }
        Ok(())
    }

    /// Enroll (or re-enroll) this daemon with a Control Plane hub using a fresh refresh token.
    /// Persists the initial lease (`0600`) and immediately performs the first rotation so the
    /// bootstrap token is burned and a RAM-only access token becomes live right away.
    pub async fn enroll(
        &self,
        hub_url: &str,
        refresh_token: &str,
    ) -> Result<HubLeaseClientStatus, String> {
        let clean_url = hub_url.trim().trim_end_matches('/').to_string();
        let clean_tok = refresh_token.trim().to_string();
        if clean_url.is_empty() || !clean_tok.starts_with(REFRESH_TOKEN_PREFIX) {
            return Err(
                "Valid hub_url and mdk_irt_... refresh_token are required for enrollment"
                    .to_string(),
            );
        }
        crate::extensions::validate_outbound_http_url(&clean_url, &[])
            .map_err(|e| format!("Invalid hub_url for enrollment: {e}"))?;
        {
            let _guard = self.rotate_lock.lock().await;
            let initial = StoredHubLeaseFile {
                hub_url: clean_url.clone(),
                infra_id: None,
                family_id: None,
                refresh_token: clean_tok,
                updated_at: Some(Utc::now()),
            };
            self.save_stored_file_atomic(&initial)?;
            *self.active_access.write().await = None;
            let mut st = self.status.write().await;
            st.configured = true;
            st.state = HubLeaseClientState::PendingInitialRotation;
            st.hub_url = Some(clean_url);
            st.last_error = None;
        }
        self.rotate_now().await?;
        Ok(self.status().await)
    }

    /// Perform a single-use refresh token rotation against the Control Plane hub.
    /// Serialized behind `rotate_lock` so concurrent callers NEVER replay the same refresh token.
    pub async fn rotate_now(&self) -> Result<Duration, String> {
        let _guard = self.rotate_lock.lock().await;
        self.rotate_locked().await
    }

    async fn rotate_locked(&self) -> Result<Duration, String> {
        let Some(stored) = self.load_stored_file() else {
            let mut st = self.status.write().await;
            st.configured = false;
            st.state = HubLeaseClientState::Unconfigured;
            return Err("Hub lease not configured".to_string());
        };

        let url = format!(
            "{}/api/v1/infra-leases/rotate",
            stored.hub_url.trim_end_matches('/')
        );
        crate::extensions::validate_outbound_http_url(&url, &[])
            .map_err(|e| format!("Blocked hub lease rotate URL: {e}"))?;
        let http = self
            .http
            .as_ref()
            .ok_or_else(|| "Hardened hub HTTP client unavailable".to_string())?;
        let resp = match http
            .post(&url)
            .json(&RotateInfraLeaseRequest {
                refresh_token: stored.refresh_token.clone(),
            })
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("Hub unreachable during lease rotation: {e}");
                let mut st = self.status.write().await;
                st.state = HubLeaseClientState::TransientError;
                st.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        let status_code = resp.status();
        let body_bytes = crate::net_security::read_bounded_response_bytes(resp, 512 * 1024)
            .await
            .map_err(|e| format!("Failed reading hub rotate response: {e}"))?;

        if status_code.is_success() {
            let parsed: RotateInfraLeaseResponse = serde_json::from_slice(&body_bytes)
                .map_err(|e| format!("Invalid hub rotate response JSON: {e}"))?;
            let now = Utc::now();
            let updated_file = StoredHubLeaseFile {
                hub_url: stored.hub_url.clone(),
                infra_id: Some(parsed.family.infra_id.clone()),
                family_id: Some(parsed.family.family_id.clone()),
                refresh_token: parsed.refresh_token.clone(),
                updated_at: Some(now),
            };
            self.save_stored_file_atomic(&updated_file)?;

            let access_exp = parsed
                .family
                .access_expires_at
                .unwrap_or_else(|| now + chrono::Duration::seconds(parsed.family.access_ttl_secs as i64));
            let ttl_secs = parsed.family.access_ttl_secs.max(MIN_ACCESS_TTL_SECS);
            let next_sleep_secs = ((ttl_secs as f64) * 0.75)
                .round()
                .max(10.0)
                .min(ttl_secs.saturating_sub(30).max(10) as f64) as u64;

            *self.active_access.write().await = Some(ActiveAccessLease {
                access_token: parsed.access_token,
                access_expires_at: access_exp,
                access_ttl_secs: ttl_secs,
            });
            let mut st = self.status.write().await;
            st.configured = true;
            st.state = HubLeaseClientState::Active;
            st.hub_url = Some(stored.hub_url);
            st.infra_id = Some(parsed.family.infra_id);
            st.family_id = Some(parsed.family.family_id);
            st.rotation_count = parsed.family.rotation_count;
            st.access_expires_at = Some(access_exp);
            st.last_rotated_at = Some(now);
            st.last_error = None;
            return Ok(Duration::from_secs(next_sleep_secs));
        }

        let err_json: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
        let err_msg = err_json
            .get("error")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("Hub returned HTTP {}", status_code.as_u16()));

        if status_code == reqwest::StatusCode::UNAUTHORIZED {
            // Permanent auth failure (reuse detected, revoked, or expired) — wipe RAM access token immediately!
            *self.active_access.write().await = None;
            let mut st = self.status.write().await;
            if err_json
                .get("reuse_detected")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                st.state = HubLeaseClientState::CompromisedReuseDetected;
                tracing::error!(
                    hub_url = %stored.hub_url,
                    "SECURITY ALERT: Control plane locked this station's lease due to refresh token reuse!"
                );
            } else {
                st.state = HubLeaseClientState::Revoked;
                tracing::warn!(
                    hub_url = %stored.hub_url,
                    error = %err_msg,
                    "Control plane rejected station lease rotation (revoked/expired)"
                );
            }
            st.last_error = Some(err_msg.clone());
            return Err(err_msg);
        }

        let mut st = self.status.write().await;
        st.state = HubLeaseClientState::TransientError;
        st.last_error = Some(err_msg.clone());
        Err(err_msg)
    }

    /// Return a live in-memory access token (`mdk_iat_...`), rotating proactively if missing
    /// or within 45 seconds of expiry.
    pub async fn ensure_valid_access_token(&self) -> Result<(String, String), String> {
        let now = Utc::now();
        {
            let guard = self.active_access.read().await;
            let hub_url = self.status.read().await.hub_url.clone();
            if let (Some(active), Some(url)) = (guard.as_ref(), hub_url) {
                let margin = chrono::Duration::seconds(
                    (active.access_ttl_secs / 5).clamp(15, 60) as i64,
                );
                if active.access_expires_at > now + margin {
                    return Ok((url, active.access_token.clone()));
                }
            }
        }

        // Acquire rotate lock, then double-check in case another concurrent task just rotated.
        let _lock = self.rotate_lock.lock().await;
        {
            let guard = self.active_access.read().await;
            let hub_url = self.status.read().await.hub_url.clone();
            if let (Some(active), Some(url)) = (guard.as_ref(), hub_url) {
                let margin = chrono::Duration::seconds(
                    (active.access_ttl_secs / 5).clamp(15, 60) as i64,
                );
                if active.access_expires_at > Utc::now() + margin {
                    return Ok((url, active.access_token.clone()));
                }
            }
        }

        self.rotate_locked().await?;
        let guard = self.active_access.read().await;
        let hub_url = self.status.read().await.hub_url.clone();
        match (guard.as_ref(), hub_url) {
            (Some(active), Some(url)) => Ok((url, active.access_token.clone())),
            _ => Err("No active hub access token available after rotation".to_string()),
        }
    }

    /// Transparently resolve a secret JIT from the Control Plane hub using this machine's
    /// short-lived RAM-only access token (`mdk_iat_...`). Retries once on 401 after rotating.
    pub async fn resolve_secret_from_hub(
        &self,
        secret_id: Option<&str>,
        secret_name: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<BrokeredSecretResolveResponse, String> {
        if !self.is_configured().await {
            return Err("Station is not enrolled with a Control Plane hub lease".to_string());
        }

        let payload = BrokeredSecretResolveRequest {
            secret_id: secret_id.map(String::from),
            secret_name: secret_name.map(String::from),
            project_id: project_id.map(String::from),
        };

        for attempt in 0..2 {
            let (hub_url, access_token) = if attempt == 0 {
                self.ensure_valid_access_token().await?
            } else {
                self.rotate_now().await?;
                let guard = self.active_access.read().await;
                let url = self
                    .status
                    .read()
                    .await
                    .hub_url
                    .clone()
                    .ok_or_else(|| "Missing hub_url".to_string())?;
                let tok = guard
                    .as_ref()
                    .map(|a| a.access_token.clone())
                    .ok_or_else(|| "Missing access token after retry rotation".to_string())?;
                (url, tok)
            };

            let url = format!("{}/api/v1/infra-leases/secrets/resolve", hub_url.trim_end_matches('/'));
            crate::extensions::validate_outbound_http_url(&url, &[])
                .map_err(|e| format!("Blocked hub secret broker URL: {e}"))?;
            let http = self
                .http
                .as_ref()
                .ok_or_else(|| "Hardened hub HTTP client unavailable".to_string())?;
            let resp = http
                .post(&url)
                .bearer_auth(&access_token)
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("Hub secret broker request failed: {e}"))?;

            if resp.status() == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
                continue;
            }
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let bytes = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                    .await
                    .unwrap_or_default();
                let body = String::from_utf8_lossy(&bytes);
                let msg = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                    .unwrap_or_else(|| {
                        let snippet: String = body.trim().chars().take(256).collect();
                        format!("Hub broker HTTP {status}: {snippet}")
                    });
                return Err(msg);
            }
            let ok_bytes = crate::net_security::read_bounded_response_bytes(resp, 1024 * 1024)
                .await
                .map_err(|e| format!("Hub broker response rejected: {e}"))?;
            return serde_json::from_slice::<BrokeredSecretResolveResponse>(&ok_bytes)
                .map_err(|e| format!("Invalid hub broker secret JSON: {e}"));
        }

        Err("Hub secret broker rejected access token even after rotation".to_string())
    }
}

/// Spawn the unattended background auto-rotation loop for a remote Station daemon.
/// If this daemon has no `hub-lease.json` enrolled, the loop idles quietly until enrolled.
pub fn spawn_hub_lease_refresher(state: AppState) {
    tokio::spawn(async move {
        let mut backoff_secs: u64 = 5;
        loop {
            let st = state.hub_lease.status().await;
            if !st.configured {
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
            if matches!(
                st.state,
                HubLeaseClientState::CompromisedReuseDetected | HubLeaseClientState::Revoked
            ) {
                // Stop hammering hub until operator re-enrolls a fresh lease.
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }

            match state.hub_lease.rotate_now().await {
                Ok(next_sleep) => {
                    backoff_secs = 5;
                    tracing::debug!(
                        sleep_secs = next_sleep.as_secs(),
                        "Hub lease auto-rotated; next proactive refresh scheduled"
                    );
                    tokio::time::sleep(next_sleep).await;
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        retry_in_secs = backoff_secs,
                        "Hub lease auto-rotation deferred; will retry"
                    );
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(60);
                }
            }
        }
    });
}

/// `GET /api/v1/hub-lease/status` — inspect this daemon's enrollment & auto-rotation state with a Control Plane hub.
pub async fn api_hub_lease_status(State(state): State<AppState>) -> Json<Value> {
    let status = state.hub_lease.status().await;
    Json(json!({
        "ok": true,
        "hub_lease": status,
    }))
}

#[derive(Debug, Deserialize)]
pub struct EnrollHubLeaseRequest {
    pub hub_url: String,
    pub refresh_token: String,
}

/// `POST /api/v1/hub-lease/enroll` — enroll this daemon with a Control Plane hub using an issued `mdk_irt_...` token.
pub async fn api_hub_lease_enroll(
    State(state): State<AppState>,
    Json(req): Json<EnrollHubLeaseRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.hub_lease.enroll(&req.hub_url, &req.refresh_token).await {
        Ok(status) => Ok(Json(json!({
            "ok": true,
            "hub_lease": status,
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_stored_file_atomic_writes_0600_and_rejects_symlink() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-hub-lease-r6-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let client = HubLeaseClient::new(&db_path, None, None);

        let lease = StoredHubLeaseFile {
            hub_url: "https://hub.example.com".into(),
            infra_id: Some("station-1".into()),
            family_id: Some("fam-1".into()),
            refresh_token: "mdk_irt_secret_token_value".into(),
            updated_at: Some(Utc::now()),
        };
        client.save_stored_file_atomic(&lease).unwrap();
        assert!(client.storage_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&client.storage_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "hub-lease.json must have 0600 permissions");

            // Symlink at storage_path must be rejected
            let target = tmp.join("clobber-target.txt");
            std::fs::write(&target, b"original").unwrap();
            std::fs::remove_file(&client.storage_path).unwrap();
            std::os::unix::fs::symlink(&target, &client.storage_path).unwrap();
            assert!(client.save_stored_file_atomic(&lease).is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
