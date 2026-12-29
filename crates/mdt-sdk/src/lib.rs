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
    DEFAULT_CORE_URL, MAX_HTTP_RESPONSE_BYTES, SafeDnsResolver, ServiceHealthCheck,
    build_safe_http_client, check_health, is_loopback_host, push_infra_telemetry,
    read_response_text_capped, register_tool, register_tools, validate_outbound_url,
};
pub use infra::{
    ComputeTelemetry, DiskTelemetry, HealthState, InfraKind, InfraTelemetryIngest, UpsTelemetry,
};
pub use server::{
    HealthPayload, constant_time_eq, generate_random_bearer_token, health_handler, health_router,
    is_loopback_bind_addr, read_auth_token_file, require_auth_for_bind, resolve_service_auth_token,
    verify_bearer_token, verify_bearer_token_strict,
};
pub use wire::{
    CompatibilityRequirements, DeclaredPermissions, InvokeRequest, InvokeResponse, PolicyEffect,
    ReviewWorkflow, ToolManifest, ToolTransport,
};
