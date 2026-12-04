use aet_sdk::{
    HealthState, InfraKind, InfraTelemetryIngest, push_infra_telemetry,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tracing::warn;

use crate::host::{collect_host_metrics, derive_host_health};
use crate::nut::{collect_ups_telemetry, derive_ups_health};

/// Configuration for a telemetry collection run.
#[derive(Debug, Clone)]
pub struct CollectorConfig {
    pub core_url: String,
    pub node_id: String,
    pub node_name: String,
    pub host_kind: InfraKind,
    /// Optional NUT UPS target (e.g. `cyberpower@localhost`).
    pub ups_target: Option<String>,
    /// Optional explicit node ID for the UPS entity (defaults to `<node_id>-ups`).
    pub ups_node_id: Option<String>,
    /// Optional display name for the UPS entity.
    pub ups_display_name: Option<String>,
    /// Path or binary name for `upsc`.
    pub upsc_bin: String,
    /// User-supplied labels attached to telemetry payloads.
    pub labels: BTreeMap<String, String>,
}

/// Collect current Linux host metrics and (optionally) NUT UPS telemetry into `InfraTelemetryIngest` payloads.
pub async fn collect_payloads(cfg: &CollectorConfig) -> Vec<InfraTelemetryIngest> {
    let mut payloads = Vec::new();

    let host = collect_host_metrics();
    let host_health = derive_host_health(&host.compute);
    let host_extra = json!({
        "collector": "aet-ups-collector",
        "cpu_cores": host.cpu_cores,
        "loadavg": host.loadavg,
        "thermal_zones": host.thermal_zones,
    });

    payloads.push(InfraTelemetryIngest {
        node_id: cfg.node_id.clone(),
        name: cfg.node_name.clone(),
        kind: cfg.host_kind.clone(),
        health: Some(host_health),
        compute: Some(host.compute),
        ups: None,
        labels: cfg.labels.clone(),
        extra: host_extra,
    });

    if let Some(ups_target) = &cfg.ups_target {
        let ups_node_id = cfg
            .ups_node_id
            .clone()
            .unwrap_or_else(|| format!("{}-ups", cfg.node_id));
        let ups_name = cfg
            .ups_display_name
            .clone()
            .unwrap_or_else(|| format!("UPS ({ups_target})"));

        match collect_ups_telemetry(&cfg.upsc_bin, ups_target).await {
            Ok(ups) => {
                let ups_health = derive_ups_health(&ups);
                let mut labels = cfg.labels.clone();
                labels.insert("nut_target".into(), ups_target.clone());
                labels.insert("host_node_id".into(), cfg.node_id.clone());

                payloads.push(InfraTelemetryIngest {
                    node_id: ups_node_id,
                    name: ups_name,
                    kind: InfraKind::Ups,
                    health: Some(ups_health),
                    compute: None,
                    ups: Some(ups),
                    labels,
                    extra: json!({
                        "collector": "aet-ups-collector",
                        "source": "nut-upsc",
                        "target": ups_target,
                    }),
                });
            }
            Err(e) => {
                warn!(target = %ups_target, error = %e, "failed to query NUT upsc; reporting UPS offline");
                let mut labels = cfg.labels.clone();
                labels.insert("nut_target".into(), ups_target.clone());
                payloads.push(InfraTelemetryIngest {
                    node_id: ups_node_id,
                    name: ups_name,
                    kind: InfraKind::Ups,
                    health: Some(HealthState::Offline),
                    compute: None,
                    ups: None,
                    labels,
                    extra: json!({
                        "collector": "aet-ups-collector",
                        "source": "nut-upsc",
                        "target": ups_target,
                        "error": e.to_string(),
                    }),
                });
            }
        }
    }

    payloads
}

/// Collect and push all configured telemetry payloads once to `auto-entity`.
pub async fn push_once(cfg: &CollectorConfig) -> Result<Vec<Value>> {
    let payloads = collect_payloads(cfg).await;
    let mut responses = Vec::with_capacity(payloads.len());
    for payload in &payloads {
        let resp = push_infra_telemetry(&cfg.core_url, payload).await?;
        responses.push(resp);
    }
    Ok(responses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn pushes_real_host_telemetry_to_mock_auto_entity_server() {
        let received: Arc<Mutex<Vec<InfraTelemetryIngest>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = received.clone();

        let mock_core = Router::new().route(
            "/api/v1/infra/telemetry",
            post(move |Json(payload): Json<InfraTelemetryIngest>| async move {
                rec_clone.lock().unwrap().push(payload);
                Json(json!({ "ok": true, "seq": 1 }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, mock_core).await.unwrap();
        });

        let cfg = CollectorConfig {
            core_url: format!("http://{addr}"),
            node_id: "homelab-node-1".into(),
            node_name: "Homelab Primary".into(),
            host_kind: InfraKind::HomelabHost,
            ups_target: None,
            ups_node_id: None,
            ups_display_name: None,
            upsc_bin: "upsc".into(),
            labels: BTreeMap::from([("rack".into(), "closet".into())]),
        };

        let responses = push_once(&cfg).await.unwrap();
        assert_eq!(responses.len(), 1);

        let captured = received.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].node_id, "homelab-node-1");
        assert_eq!(captured[0].kind, InfraKind::HomelabHost);
        let compute = captured[0].compute.as_ref().unwrap();
        // On Linux hosts, /proc/meminfo & /proc/uptime are present.
        assert!(compute.memory_total_mb.is_some());
        assert!(compute.uptime_sec.is_some());

        server.abort();
    }
}
