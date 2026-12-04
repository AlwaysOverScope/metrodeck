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

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use metrodeck_protocol::{
    BrokeredSecretResolveRequest, BrokeredSecretResolveResponse, InfraLeaseAuditAction,
    InfraTokenFamilyInfo, IssueInfraLeaseRequest, IssueInfraLeaseResponse, ProjectSecretSpec,
    RevokeInfraLeaseRequest, RevokeInfraLeaseResponse, RotateInfraLeaseRequest,
    RotateInfraLeaseResponse,
};
use metrodeck_store::RotateRefreshOutcome;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::{json, Value};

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

/// `POST /api/v1/infras/{id}/leases` — mint a new per-infra rotating token family.
/// Returns raw `access_token` + `refresh_token` ONCE; only SHA-256 hashes are persisted.
pub async fn api_issue_infra_lease(
    State(state): State<AppState>,
    Path(infra_id): Path<String>,
    Json(req): Json<IssueInfraLeaseRequest>,
) -> Result<Json<IssueInfraLeaseResponse>, (StatusCode, Json<Value>)> {
    let infra_id_trimmed = infra_id.trim();
    if infra_id_trimmed.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "infra_id is required" })),
        ));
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

    let access_token = generate_random_token(ACCESS_TOKEN_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let refresh_token = generate_random_token(REFRESH_TOKEN_PREFIX).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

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
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("failed to persist lease: {e}") })),
            )
        })?;

    Ok(Json(IssueInfraLeaseResponse {
        ok: true,
        family,
        access_token,
        refresh_token,
    }))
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

    let value = crate::secrets::resolve_secret_value(&state, &spec)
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
