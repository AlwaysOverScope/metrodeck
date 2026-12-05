//! `lock-ai` External Plugin SPI endpoints (`/spi/lockai/invoke`, `/spi/lockai/request`, `/spi/lockai/manifest`).
//!
//! Wire-compatible with `lock-ai/pkg/requests/plugin.go`:
//! - When an agent inside a `lock-ai` microVM/bwrap sandbox calls `lockctl call <tool>`,
//!   `lock-ai` POSTs to `/spi/lockai/invoke`.
//! - When an agent calls `lockctl req permission|feature|tool`, `lock-ai` POSTs to `/spi/lockai/request`,
//!   which creates a durable `ApprovalItem` and pings the operator's Android phone!

use metrodeck_protocol::{
    ApprovalContinuation, ApprovalItem, ApprovalKind, ApprovalStatus, LockAiInvokeRequest,
    LockAiInvokeResponse, LockAiPluginManifest, LockAiPluginRequestDecision,
    LockAiPluginRequestEvent, ToolInvokeRequest,
};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use crate::state::AppState;

fn verify_spi_auth(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let configured = state.config.spi_auth_token.trim();
    if configured.is_empty() {
        return Err((
            StatusCode::UNAUTHORIZED,
            "spi auth token is not configured".into(),
        ));
    }
    let expected = format!("Bearer {configured}");
    let actual = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if crate::auth::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "invalid spi bearer token".into()))
    }
}

pub async fn spi_manifest(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<LockAiPluginManifest>, (StatusCode, String)> {
    verify_spi_auth(&state, &headers)?;
    let mut manifest = state
        .tools
        .build_lockai_plugin_manifest(&state.config.spi_base_url, "")
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    manifest.auth_token.clear();
    Ok(Json(manifest))
}

pub async fn spi_invoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LockAiInvokeRequest>,
) -> Result<Json<LockAiInvokeResponse>, (StatusCode, String)> {
    verify_spi_auth(&state, &headers)?;

    let tool_name = req
        .tool
        .strip_prefix("plugin.")
        .unwrap_or(&req.tool)
        .to_string();

    let mut meta = req.metadata.clone();
    meta.insert("sandbox_id".into(), req.sandbox_id.clone());
    meta.insert("session_id".into(), req.session_id.clone());
    if !req.agent_name.is_empty() {
        meta.insert("agent_name".into(), req.agent_name.clone());
    }

    match state
        .tools
        .invoke(ToolInvokeRequest {
            tool_name,
            requester_entity_id: if req.agent_name.is_empty() {
                None
            } else {
                Some(req.agent_name)
            },
            project_id: meta.get("project_id").cloned(),
            args: req.args,
            metadata: meta,
        })
        .await
    {
        Ok(resp) => Ok(Json(LockAiInvokeResponse {
            ok: resp.ok,
            result: resp.result,
            error: resp.error,
            metadata: resp
                .approval_id
                .map(|id| [("approval_id".into(), id)].into_iter().collect())
                .unwrap_or_default(),
        })),
        Err(e) => Ok(Json(LockAiInvokeResponse {
            ok: false,
            result: None,
            error: Some(e.to_string()),
            metadata: Default::default(),
        })),
    }
}

pub async fn spi_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(ev): Json<LockAiPluginRequestEvent>,
) -> Result<Json<LockAiPluginRequestDecision>, (StatusCode, String)> {
    verify_spi_auth(&state, &headers)?;

    let ar = ev.request;
    // Resolve the originating host_id authoritatively from our stored agent sessions by sandbox_id
    // before falling back to event metadata or "local-default".
    let resolved_session = state
        .store
        .list_agent_sessions()
        .ok()
        .and_then(|sessions| sessions.into_iter().find(|s| s.sandbox_id == ar.sandbox_id));
    let host_id = resolved_session
        .as_ref()
        .map(|s| s.host_id.clone())
        .filter(|h| !h.trim().is_empty())
        .or_else(|| ar.metadata.get("host_id").cloned())
        .unwrap_or_else(|| "local-default".into());
    let resolved_project_id = ar
        .metadata
        .get("project_id")
        .cloned()
        .or_else(|| resolved_session.as_ref().and_then(|s| s.project_id.clone()));
    let kind = if ar.kind == "permission" {
        ApprovalKind::LockAiPermission
    } else {
        ApprovalKind::LockAiFeatureOrTool
    };

    let now = Utc::now();
    let approval_id = format!("apr_{}", Uuid::now_v7().simple());
    let title = if ar.title.is_empty() {
        format!("lock-ai {} request: {}", ar.kind, ar.target)
    } else {
        ar.title.clone()
    };
    let summary = format!(
        "Agent '{}' in sandbox '{}' requested {} for '{}': {}",
        ar.agent_name, ar.sandbox_id, ar.kind, ar.target, ar.justification
    );

    let approval = ApprovalItem {
        id: approval_id.clone(),
        kind,
        title: title.clone(),
        summary: summary.clone(),
        status: ApprovalStatus::Pending,
        requester_entity_id: if ar.agent_name.is_empty() {
            None
        } else {
            Some(ar.agent_name.clone())
        },
        project_id: resolved_project_id,
        target: Some(ar.target.clone()),
        preview: json!({
            "lockai_request_id": ar.id,
            "kind": ar.kind,
            "sandbox_id": ar.sandbox_id,
            "session_id": ar.session_id,
            "agent_name": ar.agent_name,
            "target": ar.target,
            "scope": ar.scope,
            "ttl_seconds": ar.ttl_seconds,
            "justification": ar.justification,
            "spec": ar.spec,
        }),
        on_approve_action: Some(ApprovalContinuation::ApproveLockAiRequest {
            host_id,
            sandbox_id: ar.sandbox_id.clone(),
            request_id: ar.id.clone(),
            ttl_seconds: if ar.ttl_seconds > 0 {
                Some(ar.ttl_seconds)
            } else {
                None
            },
        }),
        decision_note: None,
        decided_by: None,
        execution_result: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
    };

    let _ = state.store.create_approval(approval);
    state
        .tools
        .notify_phone(
            &approval_id,
            &title,
            &summary,
            "high",
            json!({ "lockai_request_id": ar.id, "target": ar.target }),
        )
        .await;

    // Defer to human operator via Android/Dashboard (never auto-escalate silently!).
    Ok(Json(LockAiPluginRequestDecision {
        action: "defer".into(),
        note: format!(
            "Queued in metrodeck approval inbox ({approval_id}) and pushed to operator phone."
        ),
        ttl_seconds: None,
        metadata: [("approval_id".into(), approval_id)].into_iter().collect(),
        register_plugin: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use axum::http::HeaderValue;
    use metrodeck_store::Store;

    #[tokio::test]
    async fn spi_auth_fails_closed_when_empty_and_manifest_requires_auth_and_redacts_token() {
        let tmp = std::env::temp_dir().join(format!("ae-spi-sec-{}", Uuid::now_v7().simple()));
        let empty_cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test1.db"),
            spi_auth_token: String::new(),
            ..AppConfig::default()
        };
        let state_empty = AppState::new(empty_cfg, Store::open_in_memory().unwrap());
        let headers = HeaderMap::new();
        assert_eq!(
            spi_manifest(State(state_empty), headers.clone())
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );

        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials2"),
            workspaces_dir: tmp.join("workspaces2"),
            db_path: tmp.join("test2.db"),
            spi_auth_token: "spi-secret-token-xyz".into(),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        // Missing auth -> 401
        assert_eq!(
            spi_manifest(State(state.clone()), HeaderMap::new())
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );

        // Valid auth -> 200 with redacted auth_token
        let mut ok_headers = HeaderMap::new();
        ok_headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer spi-secret-token-xyz"),
        );
        let manifest = spi_manifest(State(state), ok_headers).await.unwrap().0;
        assert!(
            manifest.auth_token.is_empty(),
            "spi_manifest must never leak raw spi_auth_token"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
