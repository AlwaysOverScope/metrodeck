use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Category of infrastructure resource monitored by `metrodeck` and `metrodeck`.
/// Wire-compatible with `metrodeck_protocol::InfraKind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraKind {
    HomelabHost,
    ProxmoxNode,
    ProxmoxVm,
    DockerHost,
    Ups,
    Nas,
    NetworkDevice,
    Sensor,
    Custom(String),
}

/// Health classification for an infrastructure node.
/// Wire-compatible with `metrodeck_protocol::HealthState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Healthy,
    Warning,
    Critical,
    Offline,
    #[default]
    Unknown,
}

/// UPS-specific telemetry (compatible with NUT `upsc`, `apcupsd`, or SNMP exporters).
/// Wire-compatible with `metrodeck_protocol::UpsTelemetry`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpsTelemetry {
    /// e.g. `"OL"` (Online), `"OB"` (On Battery), `"OB LB"` (Low Battery), `"OL CHRG"`.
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
/// Wire-compatible with `metrodeck_protocol::DiskTelemetry`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskTelemetry {
    pub mount_point: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_type: Option<String>,
    pub used_gb: f64,
    pub total_gb: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_mb_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_mb_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_util_pct: Option<f64>,
    #[serde(default)]
    pub is_db_disk: bool,
}

/// Compute/host telemetry for homelab servers, Proxmox nodes, and VMs.
/// Wire-compatible with `metrodeck_protocol::ComputeTelemetry`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_pressure_avg10_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_size_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_loop_stall_ms: Option<u64>,
}

/// Telemetry ingest payload pushed to `metrodeck`'s `POST /api/v1/infra/telemetry`.
/// Wire-compatible with `metrodeck_protocol::InfraTelemetryIngest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn infra_ingest_matches_ae_protocol_wire_format() {
        let ingest = InfraTelemetryIngest {
            node_id: "ups-rack-1".into(),
            name: "Main Rack UPS".into(),
            kind: InfraKind::Ups,
            health: Some(HealthState::Healthy),
            compute: None,
            ups: Some(UpsTelemetry {
                status: "OL".into(),
                battery_charge_pct: Some(100.0),
                battery_runtime_sec: Some(2400),
                load_pct: Some(28.0),
                input_voltage: Some(121.4),
                output_watts: Some(180.0),
            }),
            labels: BTreeMap::from([("location".into(), "rack-a".into())]),
            extra: json!({ "source": "nut" }),
        };

        let val = serde_json::to_value(&ingest).expect("serialize ingest");
        assert_eq!(val["kind"], "ups");
        assert_eq!(val["health"], "healthy");
        assert_eq!(val["ups"]["status"], "OL");
        assert_eq!(val["ups"]["battery_runtime_sec"], 2400);

        let decoded: InfraTelemetryIngest =
            serde_json::from_value(val).expect("deserialize ingest");
        assert_eq!(decoded, ingest);
    }
}
