use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;

use crate::validate::validate_local_systemd_unit;
use crate::{HostError, HostProvider, HostResult, LockAiClient};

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
            let out = Command::new("systemctl")
                .args(["start", "--", unit])
                .output()
                .await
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
            let out = Command::new("systemctl")
                .args(["stop", "--", unit])
                .output()
                .await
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
