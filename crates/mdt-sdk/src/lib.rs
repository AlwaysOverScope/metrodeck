//! Shared SDK for `auto-entity-tools` external tool providers and telemetry collectors.
//!
//! Provides wire-compatible types matching `auto-entity`'s `ae-protocol`, registration
//! and telemetry HTTP clients, and shared Axum server helpers.

pub mod client;
pub mod infra;
pub mod server;
pub mod wire;

pub use client::{
    DEFAULT_CORE_URL, ServiceHealthCheck, check_health, push_infra_telemetry, register_tool,
    register_tools,
};
pub use infra::{ComputeTelemetry, HealthState, InfraKind, InfraTelemetryIngest, UpsTelemetry};
pub use server::{HealthPayload, health_handler, health_router, verify_bearer_token};
pub use wire::{
    DeclaredPermissions, InvokeRequest, InvokeResponse, PolicyEffect, ReviewWorkflow, ToolManifest,
    ToolTransport,
};
