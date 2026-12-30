use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Category of infrastructure resource monitored by `metrodeck`.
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

/// Per-disk / per-filesystem storage capacity and live I/O telemetry for a host machine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskTelemetry {
    /// Mount point or drive root (e.g. `/`, `/mnt/data`, `C:\`, `D:\`).
    pub mount_point: String,
    /// Block device or volume identifier when known (e.g. `sda1`, `nvme0n1p2`, `dm-0`, `C:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Filesystem type when known (e.g. `ext4`, `xfs`, `ntfs`, `apfs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_type: Option<String>,
    pub used_gb: f64,
    pub total_gb: f64,
    /// Live read throughput in MB/s (delta over the previous telemetry sample).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_mb_s: Option<f64>,
    /// Live write throughput in MB/s (delta over the previous telemetry sample).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_mb_s: Option<f64>,
    /// Live device busy / utilization percentage (0.0–100.0) when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_util_pct: Option<f64>,
    /// True if this mount hosts the daemon's active SQLite database.
    #[serde(default)]
    pub is_db_disk: bool,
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
    /// All local physical disks / mounted filesystems with capacity and live I/O metrics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskTelemetry>,
    /// Linux PSI I/O stall pressure (`some avg10` from `/proc/pressure/io`, 0.0–100.0%).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_pressure_avg10_pct: Option<f64>,
    /// Recent SQLite probe / checkpoint latency in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_latency_ms: Option<u64>,
    /// Active SQLite database + WAL size on disk in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_size_mb: Option<f64>,
    /// Decaying 5-minute peak Tokio event-loop wake lag in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_loop_stall_ms: Option<u64>,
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
