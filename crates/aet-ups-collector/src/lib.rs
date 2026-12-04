//! `aet-ups-collector`: Homelab host & NUT UPS telemetry collector for `auto-entity`.
//!
//! Reads Linux `/proc/meminfo`, `/proc/loadavg`, `/proc/uptime`, and `/sys/class/thermal`,
//! optionally queries NUT `upsc <ups_name>`, and pushes `InfraTelemetryIngest` payloads
//! to `auto-entity`'s `POST /api/v1/infra/telemetry`.

pub mod collector;
pub mod host;
pub mod nut;

pub use collector::{CollectorConfig, collect_payloads, push_once};
pub use host::{
    HostMetrics, LoadAvg, MemInfo, ThermalReading, collect_host_metrics, derive_host_health,
    parse_loadavg, parse_meminfo, parse_uptime,
};
pub use nut::{collect_ups_telemetry, derive_ups_health, parse_upsc_output};
