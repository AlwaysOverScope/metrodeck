use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Category of infrastructure resource monitored by `auto-entity-dashboards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraKind {
    HomelabHost,
    ProxmoxNode,
    ProxmoxVm,
    DockerHost,
    DigitalOceanDroplet,
    CloudVm,
    Ups,
    Nas,
    NetworkDevice,
    Sensor,
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Healthy,
    Warning,
    Critical,
    Offline,
    Unknown,
}

impl Default for HealthState {
    fn default() -> Self {
        Self::Unknown
    }
}

/// UPS-specific telemetry (compatible with NUT `upsc`, `apcupsd`, or SNMP exporters).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpsTelemetry {
    /// e.g. "OL" (Online), "OB" (On Battery), "OB LB" (Low Battery), "CHRG".
    #[serde(default)]
    pub status: String,
    /// Battery charge percentage (0.0 - 100.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_charge_pct: Option<f64>,
    /// Estimated runtime remaining in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_runtime_sec: Option<u64>,
    /// Current UPS load percentage (0.0 - 100.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_voltage: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_watts: Option<f64>,
}

/// Compute/host telemetry for homelab servers, Proxmox nodes, and VMs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComputeTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_total_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_used_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_total_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_vms: Option<u32>,
}

/// Telemetry ingest payload pushed by local collectors, Proxmox pollers, NUT/apcupsd bridges, or `-tools`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InfraTelemetryIngest {
    pub node_id: String,
    pub name: String,
    pub kind: InfraKind,
    #[serde(default)]
    pub health: Option<HealthState>,
    #[serde(default)]
    pub compute: Option<ComputeTelemetry>,
    #[serde(default)]
    pub ups: Option<UpsTelemetry>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub extra: Value,
}

/// Persisted snapshot of an infrastructure node's latest telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InfraSnapshot {
    pub node_id: String,
    pub name: String,
    pub kind: InfraKind,
    pub health: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<ComputeTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ups: Option<UpsTelemetry>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub extra: Value,
    pub alerts: Vec<String>,
    pub observed_at: DateTime<Utc>,
}

/// Dashboard summary response combining infrastructure health and entity monitoring counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardOverview {
    pub server_time: DateTime<Utc>,
    pub latest_seq: i64,
    pub infra_nodes: Vec<InfraSnapshot>,
    pub pending_approvals: usize,
    pub active_agents: usize,
    pub active_projects: usize,
    pub open_tasks: usize,
    pub registered_tools: usize,
}
