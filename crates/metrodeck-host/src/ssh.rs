use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;

use crate::validate::{validate_local_systemd_unit, validate_ssh_target};
use crate::{HostError, HostProvider, HostResult, LockAiClient};

/// Remote Linux host provider over SSH / WireGuard / Tailscale.
///
/// Expected `spec.config` fields:
/// - `ssh_target`: e.g. `"operator@10.20.0.50"`
/// - `systemd_unit`: optional (defaults to `"lockai.service"`)
pub struct SshProvider {
    client: LockAiClient,
}

impl SshProvider {
    pub fn new() -> Self {
        Self {
            client: LockAiClient::new(),
        }
    }
}

impl Default for SshProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HostProvider for SshProvider {
    fn kind(&self) -> HostProviderKind {
        HostProviderKind::Ssh
    }

    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let target = validate_ssh_target(
            spec.config
                .get("ssh_target")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    HostError::Config("ssh provider requires config.ssh_target".into())
                })?,
        )?;
        let unit = validate_local_systemd_unit(
            spec.config
                .get("systemd_unit")
                .and_then(|v| v.as_str())
                .unwrap_or("lockai.service"),
        )?;

        let out = Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "--",
                target,
                &format!("sudo systemctl start {unit}"),
            ])
            .output()
            .await
            .map_err(|e| HostError::Command(format!("ssh start {target}: {e}")))?;
        if !out.status.success() {
            return Err(HostError::Command(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let target = validate_ssh_target(
            spec.config
                .get("ssh_target")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    HostError::Config("ssh provider requires config.ssh_target".into())
                })?,
        )?;
        let unit = validate_local_systemd_unit(
            spec.config
                .get("systemd_unit")
                .and_then(|v| v.as_str())
                .unwrap_or("lockai.service"),
        )?;

        let out = Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "--",
                target,
                &format!("sudo systemctl stop {unit}"),
            ])
            .output()
            .await
            .map_err(|e| HostError::Command(format!("ssh stop {target}: {e}")))?;
        if !out.status.success() {
            return Err(HostError::Command(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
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
            provider: HostProviderKind::Ssh,
            running: healthy,
            lockai_healthy: healthy,
            endpoint: spec.lockai_endpoint.clone(),
            detail: Some(if healthy {
                "remote ssh lock-ai host healthy".into()
            } else {
                "remote ssh lock-ai host unreachable".into()
            }),
            checked_at: Utc::now(),
        })
    }
}
