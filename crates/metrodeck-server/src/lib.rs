//! `auto-entity` Core Control Plane Server (`ae-daemon`).
//!
//! Exposes versioned HTTP + resumable SSE endpoints for `auto-entity-dashboards`,
//! Android (Tauri v2 + Vue 3), CLI clients, `auto-entity-tools`, Clawtree, and `lock-ai` SPI.

pub mod account_sync;
pub mod auth;
pub mod code_review;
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

use axum::Router;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

pub use state::{AppConfig, AppState};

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
                .allow_headers(Any),
        )
        .layer(TraceLayer::new_for_http())
}
