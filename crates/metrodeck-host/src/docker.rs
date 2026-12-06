use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;

use crate::validate::{
    validate_docker_image, validate_docker_publish_port, validate_docker_runtime,
    validate_lockai_docker_name,
};
use crate::{HostError, HostProvider, HostResult, LockAiClient};

const DOCKER_CMD_TIMEOUT: Duration = Duration::from_secs(60);

/// Optional Docker / Podman container provider for homelabs that prefer container-managed `lock-ai`.
///
/// Expected `spec.config` fields:
/// - `runtime`: `"docker"` (default) or `"podman"`
/// - `container_name`: container name (defaults to `lockai-<host_id>`)
/// - `image`: image tag (e.g. `"ghcr.io/lock-ai/lock-ai:latest"`)
/// - `publish_port`: e.g. `"127.0.0.1:7700:7700"`
/// - `pass_kvm`: bool (optional, mounts `/dev/kvm` and `/dev/vhost-vsock` for MicroVMs)
pub struct DockerProvider {
    client: LockAiClient,
}

impl DockerProvider {
    pub fn new() -> Self {
        Self {
            client: LockAiClient::new(),
        }
    }
}

impl Default for DockerProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HostProvider for DockerProvider {
    fn kind(&self) -> HostProviderKind {
        HostProviderKind::Docker
    }

    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let bin = validate_docker_runtime(
            spec.config
                .get("runtime")
                .and_then(|v| v.as_str())
                .unwrap_or("docker"),
        )?;
        let raw_name = spec
            .config
            .get("container_name")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("lockai-{}", spec.id));
        let name = validate_lockai_docker_name(&raw_name)?.to_string();
        let image = validate_docker_image(
            spec.config
                .get("image")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HostError::Config("docker provider requires config.image".into()))?,
        )?;

        // First try starting an existing container; if absent, run a fresh one.
        let mut start_cmd = Command::new(bin);
        start_cmd.kill_on_drop(true).args(["start", "--", &name]);
        let start = tokio::time::timeout(DOCKER_CMD_TIMEOUT, start_cmd.output()).await;
        let started_existing = start
            .ok()
            .and_then(|r| r.ok())
            .map(|o| o.status.success())
            .unwrap_or(false);

        if !started_existing {
            let mut args = vec![
                "run".to_string(),
                "-d".to_string(),
                "--name".to_string(),
                name.clone(),
            ];
            if let Some(port) = spec.config.get("publish_port").and_then(|v| v.as_str()) {
                let valid_port = validate_docker_publish_port(port)?;
                args.push("-p".into());
                args.push(valid_port.into());
            }
            if spec
                .config
                .get("pass_kvm")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                args.push("--device".into());
                args.push("/dev/kvm".into());
                args.push("--device".into());
                args.push("/dev/vhost-vsock".into());
            }
            args.push("--".into());
            args.push(image.into());

            let mut run_cmd = Command::new(bin);
            run_cmd.kill_on_drop(true).args(&args);
            let out = tokio::time::timeout(DOCKER_CMD_TIMEOUT, run_cmd.output())
                .await
                .map_err(|_| HostError::Command(format!("{bin} run timed out")))?
                .map_err(|e| HostError::Command(format!("{bin} run: {e}")))?;
            if !out.status.success() {
                return Err(HostError::Command(
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ));
            }
        }

        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let bin = validate_docker_runtime(
            spec.config
                .get("runtime")
                .and_then(|v| v.as_str())
                .unwrap_or("docker"),
        )?;
        let raw_name = spec
            .config
            .get("container_name")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("lockai-{}", spec.id));
        let name = validate_lockai_docker_name(&raw_name)?.to_string();

        let mut stop_cmd = Command::new(bin);
        stop_cmd.kill_on_drop(true).args(["stop", "--", &name]);
        let out = tokio::time::timeout(DOCKER_CMD_TIMEOUT, stop_cmd.output())
            .await
            .map_err(|_| HostError::Command(format!("{bin} stop {name} timed out")))?
            .map_err(|e| HostError::Command(format!("{bin} stop {name}: {e}")))?;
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
            provider: HostProviderKind::Docker,
            running: healthy,
            lockai_healthy: healthy,
            endpoint: spec.lockai_endpoint.clone(),
            detail: Some(if healthy {
                "docker lock-ai container healthy".into()
            } else {
                "docker lock-ai container stopped or unreachable".into()
            }),
            checked_at: Utc::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn docker_provider_enforces_lockai_prefix() {
        let prov = DockerProvider::new();
        let spec = HostSpec {
            id: "doc-1".into(),
            name: "Docker".into(),
            provider: HostProviderKind::Docker,
            lockai_endpoint: "http://127.0.0.1:7700".into(),
            api_token: None,
            default_driver: "bwrap".into(),
            multi_tenant_vm: false,
            config: json!({
                "container_name": "postgres-prod",
                "image": "ghcr.io/lock-ai/lock-ai:latest",
            }),
        };
        assert!(matches!(prov.spin_up(&spec).await, Err(HostError::Config(_))));
        assert!(matches!(prov.spin_down(&spec).await, Err(HostError::Config(_))));
    }
}
