//! Shared Rust SDK (`mdt-sdk`) for MetroDeck host-side tool providers and telemetry collectors.
//!
//! Provides wire-compatible types matching `metrodeck-protocol` (`ToolManifest`,
//! `InvokeRequest`, `InvokeResponse`, `DeclaredPermissions`, `ReviewWorkflow`,
//! `InfraTelemetryIngest`), HTTP registration and telemetry push clients, and shared Axum
//! `/health` and bearer-token middleware helpers.
//!
//! See `docs/EXTENSIONS.md` and `docs/TOOLS.md` for full authoring guides.

pub mod client;
pub mod infra;
pub mod server;
pub mod wire;

pub use client::{
    DEFAULT_CORE_URL, ServiceHealthCheck, check_health, push_infra_telemetry, register_tool,
    register_tools,
};
pub use infra::{ComputeTelemetry, HealthState, InfraKind, InfraTelemetryIngest, UpsTelemetry};
pub use server::{
    HealthPayload, constant_time_eq, health_handler, health_router, require_auth_for_bind,
    verify_bearer_token, verify_bearer_token_strict,
};
pub use wire::{
    CompatibilityRequirements, DeclaredPermissions, InvokeRequest, InvokeResponse, PolicyEffect,
    ReviewWorkflow, ToolManifest, ToolTransport,
};
