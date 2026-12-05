//! Generic Hosting Provider abstraction for spinning up, inspecting, and tearing down
//! `lock-ai` microVM/sandbox hosts across heterogeneous homelab architectures:
//!
//! - `LocalProvider`: single bare-metal Linux homelab (systemd / direct process, no Docker needed)
//! - `DockerProvider`: optional Docker/Podman container host
//! - `ProxmoxProvider`: Proxmox VE REST API (clone KVM template like VMID 9100, start/stop/destroy)
//! - `SshProvider`: remote Linux host over SSH / WireGuard / Tailscale
//!
//! Also includes `LockAiClient` for controlling sandboxes, agent PTY sessions (`agy`, `claude`, etc.),
//! hot-registering `metrodeck` as a `lock-ai` plugin, and approving/denying agent requests.

pub mod cloud_vm;
pub mod digitalocean;
pub mod docker;
pub mod local;
pub mod lockai_client;
pub mod proxmox;
pub mod ssh;
pub(crate) mod validate;

use std::sync::Arc;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use thiserror::Error;

pub use cloud_vm::CloudVmProvider;
pub use digitalocean::DigitalOceanProvider;
pub use docker::DockerProvider;
pub use local::LocalProvider;
pub use lockai_client::{LockAiClient, LockAiMount};
pub use proxmox::ProxmoxProvider;
pub use ssh::SshProvider;

#[derive(Debug, Error)]
pub enum HostError {
    #[error("provider command failed: {0}")]
    Command(String),
    #[error("http error: {0}")]
    Http(String),
    #[error("invalid host config: {0}")]
    Config(String),
    #[error("host not found: {0}")]
    NotFound(String),
}

pub type HostResult<T> = Result<T, HostError>;

/// Uniform hosting lifecycle trait implemented by every hosting architecture backend.
#[async_trait]
pub trait HostProvider: Send + Sync {
    fn kind(&self) -> HostProviderKind;

    /// Spin up (or ensure started) the `lock-ai` host environment described by `spec`.
    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus>;

    /// Spin down (stop / tear down) the `lock-ai` host environment.
    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus>;

    /// Inspect runtime status and `lock-ai` daemon health.
    async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus>;
}

/// Dispatches host lifecycle operations to the appropriate `HostProvider` backend.
#[derive(Clone)]
pub struct HostManager {
    local: Arc<dyn HostProvider>,
    docker: Arc<dyn HostProvider>,
    proxmox: Arc<dyn HostProvider>,
    ssh: Arc<dyn HostProvider>,
    digitalocean: Arc<dyn HostProvider>,
    cloud_vm: Arc<dyn HostProvider>,
    lockai_client: LockAiClient,
}

impl HostManager {
    pub fn new() -> Self {
        Self {
            local: Arc::new(LocalProvider::new()),
            docker: Arc::new(DockerProvider::new()),
            proxmox: Arc::new(ProxmoxProvider::new()),
            ssh: Arc::new(SshProvider::new()),
            digitalocean: Arc::new(DigitalOceanProvider::new()),
            cloud_vm: Arc::new(CloudVmProvider::new()),
            lockai_client: LockAiClient::new(),
        }
    }

    pub fn lockai(&self) -> &LockAiClient {
        &self.lockai_client
    }

    fn provider_for(&self, kind: &HostProviderKind) -> &Arc<dyn HostProvider> {
        match kind {
            HostProviderKind::Local => &self.local,
            HostProviderKind::Docker => &self.docker,
            HostProviderKind::Proxmox => &self.proxmox,
            HostProviderKind::Ssh => &self.ssh,
            HostProviderKind::DigitalOcean => &self.digitalocean,
            HostProviderKind::CloudVm => &self.cloud_vm,
        }
    }

    pub async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.provider_for(&spec.provider).spin_up(spec).await
    }

    pub async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.provider_for(&spec.provider).spin_down(spec).await
    }

    pub async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.provider_for(&spec.provider).status(spec).await
    }
}

impl Default for HostManager {
    fn default() -> Self {
        Self::new()
    }
}
