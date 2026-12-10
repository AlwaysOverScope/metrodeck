use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;

use crate::validate::validate_local_systemd_unit;
use crate::{HostError, HostProvider, HostResult, LockAiClient};

const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(15);

/// Local single-node homelab provider (systemd service or direct `lockai` binary, zero Docker required).
///
/// Supported optional `spec.config` fields:
/// - `systemd_unit`: e.g. `"lockai.service"` (uses `systemctl start|stop|is-active`)
/// - `binary_path`: e.g. `"/usr/local/bin/lockai"` (fallback if not using systemd)
pub struct LocalProvider {
    client: LockAiClient,
}

impl LocalProvider {
    pub fn new() -> Self {
        Self {
            client: LockAiClient::new(),
        }
    }
}

impl Default for LocalProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HostProvider for LocalProvider {
    fn kind(&self) -> HostProviderKind {
        HostProviderKind::Local
    }

    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        if let Some(raw_unit) = spec.config.get("systemd_unit").and_then(|v| v.as_str()) {
            let unit = validate_local_systemd_unit(raw_unit)?;
            let mut cmd = Command::new("systemctl");
            cmd.args(["start", "--", unit]).kill_on_drop(true);
            let out = tokio::time::timeout(SYSTEMCTL_TIMEOUT, cmd.output())
                .await
                .map_err(|_| {
                    HostError::Command(format!(
                        "systemctl start {unit} timed out after {}s",
                        SYSTEMCTL_TIMEOUT.as_secs()
                    ))
                })?
                .map_err(|e| HostError::Command(format!("systemctl start {unit}: {e}")))?;
            if !out.status.success() {
                return Err(HostError::Command(
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ));
            }
        }
        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        if let Some(raw_unit) = spec.config.get("systemd_unit").and_then(|v| v.as_str()) {
            let unit = validate_local_systemd_unit(raw_unit)?;
            if matches!(unit, "ae-daemon.service" | "metrodeck-daemon.service") {
                return Err(HostError::Config(format!(
                    "refusing to stop control-plane service '{unit}' via LocalProvider::spin_down"
                )));
            }
            let mut cmd = Command::new("systemctl");
            cmd.args(["stop", "--", unit]).kill_on_drop(true);
            let out = tokio::time::timeout(SYSTEMCTL_TIMEOUT, cmd.output())
                .await
                .map_err(|_| {
                    HostError::Command(format!(
                        "systemctl stop {unit} timed out after {}s",
                        SYSTEMCTL_TIMEOUT.as_secs()
                    ))
                })?
                .map_err(|e| HostError::Command(format!("systemctl stop {unit}: {e}")))?;
            if !out.status.success() {
                return Err(HostError::Command(
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ));
            }
        }
        self.status(spec).await
    }

    async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let healthy = self
            .client
            .health_with_token(&spec.lockai_endpoint, spec.resolved_api_token())
            .await;
        Ok(HostRuntimeStatus {
            host_id: spec.id.clone(),
            provider: HostProviderKind::Local,
            running: healthy,
            lockai_healthy: healthy,
            endpoint: spec.lockai_endpoint.clone(),
            detail: Some(if healthy {
                "local lock-ai daemon healthy".into()
            } else {
                "local lock-ai daemon unreachable".into()
            }),
            checked_at: Utc::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_local_spec(unit: &str) -> HostSpec {
        HostSpec {
            id: "local-1".into(),
            name: "Local".into(),
            provider: HostProviderKind::Local,
            lockai_endpoint: "http://127.0.0.1:7700".into(),
            api_token: None,
            default_driver: "bwrap".into(),
            multi_tenant_vm: false,
            config: json!({ "systemd_unit": unit }),
        }
    }

    #[tokio::test]
    async fn spin_down_refuses_to_stop_control_plane_daemons() {
        let prov = LocalProvider::new();
        let err1 = prov.spin_down(&make_local_spec("ae-daemon.service")).await;
        assert!(matches!(err1, Err(HostError::Config(_))));
        let err2 = prov
            .spin_down(&make_local_spec("metrodeck-daemon.service"))
            .await;
        assert!(matches!(err2, Err(HostError::Config(_))));
        let err3 = prov.spin_down(&make_local_spec("sshd.service")).await;
        assert!(matches!(err3, Err(HostError::Config(_))));
    }
}
