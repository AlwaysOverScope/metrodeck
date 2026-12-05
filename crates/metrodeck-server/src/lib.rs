//! `metrodeck` Core Control Plane Server (`ae-daemon`).
//!
//! Exposes versioned HTTP + resumable SSE endpoints for `metrodeck`,
//! Android (Tauri v2 + Vue 3), CLI clients, `metrodeck-tools`, Clawtree, and `lock-ai` SPI.

pub mod account_sync;
pub mod auth;
pub mod code_review;
pub mod compat;
pub mod engine;
pub mod extensions;
pub mod git;
pub mod infra_leases;
pub mod infra_registry;
pub mod integrations;
pub mod interop;
pub mod mcp;
pub mod notes;
pub mod orchestrator;
pub mod peer_federation;
pub mod project_fs;
pub mod recovery;
pub mod routes;
pub mod secrets;
pub mod state;
pub mod storage_sync;
pub mod tmux;
pub mod transcript;
pub mod updater;
pub mod usage;
pub mod vm_terminal;
pub mod vscode;

use axum::http::{HeaderName, HeaderValue, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::Router;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowHeaders, Any, CorsLayer};
use tower_http::trace::TraceLayer;

pub use state::{AppConfig, AppState};

/// Respond with `Access-Control-Allow-Private-Network: true` when Chromium/Edge WebView2 sends
/// a Private/Local Network Access preflight (`Access-Control-Request-Private-Network: true`).
async fn private_network_access_middleware(req: Request<axum::body::Body>, next: Next) -> Response {
    let requested_pna = req
        .headers()
        .get("access-control-request-private-network")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mut resp = next.run(req).await;
    if requested_pna {
        resp.headers_mut().insert(
            HeaderName::from_static("access-control-allow-private-network"),
            HeaderValue::from_static("true"),
        );
    }
    resp
}

/// Build the full Axum `Router` (reused by both `ae-daemon` binary and integration tests).
pub fn build_router(state: AppState) -> Router {
    routes::router(state.clone())
        .layer(axum::middleware::from_fn_with_state(
            state,
            auth::daemon_auth_middleware,
        ))
        .layer(CompressionLayer::new())
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(AllowHeaders::mirror_request()),
        )
        .layer(axum::middleware::from_fn(private_network_access_middleware))
        .layer(TraceLayer::new_for_http())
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
