use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;

use crate::validate::{
    validate_docker_image, validate_docker_name, validate_docker_publish_port,
    validate_docker_runtime,
};
use crate::{HostError, HostProvider, HostResult, LockAiClient};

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
        let name = validate_docker_name(&raw_name)?.to_string();
        let image = validate_docker_image(
            spec.config
                .get("image")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HostError::Config("docker provider requires config.image".into()))?,
        )?;

        // First try starting an existing container; if absent, run a fresh one.
        let start = Command::new(bin).args(["start", "--", &name]).output().await;
        let started_existing = start.map(|o| o.status.success()).unwrap_or(false);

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

            let out = Command::new(bin)
                .args(&args)
                .output()
                .await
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
        let name = validate_docker_name(&raw_name)?.to_string();

        let out = Command::new(bin)
            .args(["stop", "--", &name])
            .output()
            .await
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
