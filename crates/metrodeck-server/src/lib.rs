//! `metrodeck-server` — Core Control Plane Daemon (`metrodeck-daemon`).
//!
//! Exposes versioned HTTP, WebSocket, MCP (`POST /mcp` & `--mcp` stdio), and resumable SSE
//! endpoints for MetroDeck Desktop (Tauri v2 + Vue 3), Android, CLI clients, host-side tools
//! (`mdt-*`), Clawtree views, and `lock-ai` SPI bridges.

// Core control-plane state, HTTP routing, authentication, compatibility, and self-updater
pub mod auth;
pub mod branch_runner;
pub mod cli_auto_update;
pub mod compat;
pub mod net_security;
pub mod net_routes;
pub mod routes;
pub mod short_id;
pub mod state;
pub mod updater;

// Agent execution, ACP/tmux/PTY lifecycle, session recovery, transcripts, usage quotas, and MCP
pub mod acp;
pub mod activity;
pub mod capsules;
pub mod engine;
pub mod mcp;
pub mod orchestrator;
pub mod privacy;
pub mod pty_backend;
pub mod pty_migration;
pub mod queue_supervisor;
pub mod recovery;
pub mod resource_guard;
pub mod subagent_pool;
pub mod tmux;
pub mod transcript;
pub mod usage;
pub mod vm_terminal;
pub mod vscode;

// Extensions v2, project workspace explorer, SDD notes vault, Git, and code review
pub mod code_review;
pub mod extensions;
pub mod git;
pub mod git_signing;
pub mod notes;
pub mod project_fs;
pub mod self_host;
pub mod specflow;
pub mod specflow_tasks;

// Provider integrations, host-side secrets, and multi-device encrypted sync
pub mod account_sync;
pub mod cloud_vault;
pub mod collab;
pub mod integrations;
pub mod mcp_integrations;
pub mod secret_access;
pub mod secrets;
pub mod secrets_providers;
pub mod storage_sync;

// Multi-machine homelab fleet, compute catalog/kill switch, rotating infra leases, peer federation, and WSL/Windows interop
pub mod compute;
pub mod compute_cleanup;
pub mod infra_leases;
pub mod infra_registry;
pub mod interop;
pub mod peer_federation;
pub mod peer_listener;

use axum::http::{HeaderName, HeaderValue, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::Router;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowHeaders, AllowOrigin, Any, CorsLayer};
use tower_http::trace::TraceLayer;

pub use state::{AppConfig, AppState};

/// Respond with `Access-Control-Allow-Private-Network: true` when Chromium/Edge WebView2 sends
/// a Private/Local Network Access preflight (`Access-Control-Request-Private-Network: true`)
/// from an explicitly allowlisted Origin.
async fn private_network_access_middleware(req: Request<axum::body::Body>, next: Next) -> Response {
    let requested_pna = req
        .headers()
        .get("access-control-request-private-network")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let origin_allowed = req
        .headers()
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|origin| {
            let host = req
                .headers()
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok());
            auth::is_allowed_origin(origin, host)
        })
        .unwrap_or(false);
    let mut resp = next.run(req).await;
    if requested_pna && origin_allowed {
        resp.headers_mut().insert(
            HeaderName::from_static("access-control-allow-private-network"),
            HeaderValue::from_static("true"),
        );
    }
    resp
}

/// Build the full Axum `Router` (reused by both `ae-daemon` binary and integration tests).
pub fn build_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, req_parts| {
            let host = req_parts
                .headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok());
            origin
                .to_str()
                .map(|o| auth::is_allowed_origin(o, host))
                .unwrap_or(false)
        }))
        .allow_methods(Any)
        .allow_headers(AllowHeaders::mirror_request());

    routes::router(state.clone())
        .layer(axum::middleware::from_fn_with_state(
            state,
            auth::daemon_auth_middleware,
        ))
        .layer(CompressionLayer::new())
        .layer(cors)
        .layer(axum::middleware::from_fn(private_network_access_middleware))
        .layer(
            TraceLayer::new_for_http().make_span_with(|req: &Request<axum::body::Body>| {
                // Security (COL-R6-M1): Log ONLY `req.uri().path()` and never the query string
                // so `?token=` / `?ticket=` credentials never leak into daemon traces or logs.
                tracing::info_span!(
                    "http_request",
                    method = %req.method(),
                    path = %req.uri().path(),
                    version = ?req.version(),
                )
            }),
        )
}

#[cfg(test)]
mod cors_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, StatusCode};
    use tower::ServiceExt;

    #[tokio::test]
    async fn cors_preflight_allows_private_network_and_explicit_authorization_header() {
        let store = metrodeck_store::Store::open_in_memory().expect("in-memory store");
        let state = AppState::new(AppConfig::default(), store);
        let app = build_router(state);

        for (uri, req_method, req_headers) in [
            ("/api/v1/sync", "POST", "authorization, content-type"),
            (
                "/api/v1/events/stream?after_seq=0",
                "GET",
                "authorization, last-event-id",
            ),
        ] {
            let req = Request::builder()
                .method(Method::OPTIONS)
                .uri(uri)
                .header("origin", "http://tauri.localhost")
                .header("access-control-request-method", req_method)
                .header("access-control-request-headers", req_headers)
                .header("access-control-request-private-network", "true")
                .body(Body::empty())
                .unwrap();

            let resp = app.clone().oneshot(req).await.expect("oneshot");
            assert_eq!(resp.status(), StatusCode::OK, "preflight failed for {uri}");
            assert_eq!(
                resp.headers()
                    .get("access-control-allow-private-network")
                    .and_then(|v| v.to_str().ok()),
                Some("true"),
                "missing Access-Control-Allow-Private-Network for {uri}"
            );
            let allowed_headers = resp
                .headers()
                .get("access-control-allow-headers")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            assert!(
                allowed_headers.contains("authorization"),
                "Access-Control-Allow-Headers must explicitly allow authorization (not wildcard only) for {uri}, got: {allowed_headers}"
            );
        }
    }
}
