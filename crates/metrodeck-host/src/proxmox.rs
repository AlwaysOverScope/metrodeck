use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;

use crate::{HostError, HostProvider, HostResult, LockAiClient};

/// Proxmox VE REST API host provider for spinning up and spinning down `lock-ai` KVM VMs or LXCs.
///
/// Integrates directly with `lock-ai`'s Proxmox VM template workflow (`deploy/proxmox/create-proxmox-vm.sh`).
///
/// Expected `spec.config` fields:
/// - `api_url`: e.g. `"https://proxmox.lan:8006/api2/json"`
/// - `node`: Proxmox node name, e.g. `"pve"`
/// - `vmid`: target VMID (integer), e.g. `201`
/// - `template_vmid`: optional template VMID to clone if VM doesn't exist yet (e.g. `9100`)
/// - `vm_type`: `"qemu"` (default, KVM VM with nested virt) or `"lxc"`
/// - `token_id`: e.g. `"metrodeck@pve!controller"`
/// - `token_secret_env`: env var holding the PVE API token secret (never stored plaintext in SQLite!)
/// - `insecure_tls`: bool (optional for self-signed homelab certs)
pub struct ProxmoxProvider {
    lockai: LockAiClient,
}

impl ProxmoxProvider {
    pub fn new() -> Self {
        Self {
            lockai: LockAiClient::new(),
        }
    }

    fn build_pve_client(insecure_tls: bool) -> HostResult<reqwest::Client> {
        reqwest::Client::builder()
            .danger_accept_invalid_certs(insecure_tls)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| HostError::Http(e.to_string()))
    }

    fn extract_pve_config(spec: &HostSpec) -> HostResult<PveConfig> {
        let api_url = spec
            .config
            .get("api_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| HostError::Config("proxmox requires config.api_url".into()))?
            .trim_end_matches('/')
            .to_string();
        let node = spec
            .config
            .get("node")
            .and_then(|v| v.as_str())
            .ok_or_else(|| HostError::Config("proxmox requires config.node".into()))?
            .to_string();
        let vmid = spec
            .config
            .get("vmid")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| HostError::Config("proxmox requires config.vmid".into()))?;
        let vm_type = spec
            .config
            .get("vm_type")
            .and_then(|v| v.as_str())
            .unwrap_or("qemu")
            .to_string();
        let template_vmid = spec.config.get("template_vmid").and_then(|v| v.as_u64());
        let token_id = spec
            .config
            .get("token_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let token_secret = spec
            .config
            .get("token_secret_env")
            .and_then(|v| v.as_str())
            .and_then(|env_name| std::env::var(env_name).ok())
            .unwrap_or_default();
        let insecure_tls = spec
            .config
            .get("insecure_tls")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Ok(PveConfig {
            api_url,
            node,
            vmid,
            vm_type,
            template_vmid,
            auth_header: if !token_id.is_empty() && !token_secret.is_empty() {
                Some(format!("PVEAPIToken={token_id}={token_secret}"))
            } else {
                None
            },
            insecure_tls,
        })
    }
}

impl Default for ProxmoxProvider {
    fn default() -> Self {
        Self::new()
    }
}

struct PveConfig {
    api_url: String,
    node: String,
    vmid: u64,
    vm_type: String,
    template_vmid: Option<u64>,
    auth_header: Option<String>,
    insecure_tls: bool,
}

#[async_trait]
impl HostProvider for ProxmoxProvider {
    fn kind(&self) -> HostProviderKind {
        HostProviderKind::Proxmox
    }

    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let cfg = Self::extract_pve_config(spec)?;
        let client = Self::build_pve_client(cfg.insecure_tls)?;

        // Check if target VM exists; if not and template_vmid is configured, clone it first.
        let status_url = format!(
            "{}/nodes/{}/{}/{}/status/current",
            cfg.api_url, cfg.node, cfg.vm_type, cfg.vmid
        );
        let mut req = client.get(&status_url);
        if let Some(auth) = &cfg.auth_header {
            req = req.header("Authorization", auth);
        }
        let exists = req.send().await.map(|r| r.status().is_success()).unwrap_or(false);

        if !exists {
            if let Some(tpl) = cfg.template_vmid {
                let clone_url = format!(
                    "{}/nodes/{}/{}/{}/clone",
                    cfg.api_url, cfg.node, cfg.vm_type, tpl
                );
                let mut clone_req = client.post(&clone_url).form(&[
                    ("newid", cfg.vmid.to_string()),
                    ("name", spec.name.clone()),
                    ("full", "1".to_string()),
                ]);
                if let Some(auth) = &cfg.auth_header {
                    clone_req = clone_req.header("Authorization", auth);
                }
                let resp = clone_req
                    .send()
                    .await
                    .map_err(|e| HostError::Http(format!("proxmox clone: {e}")))?;
                if !resp.status().is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(HostError::Http(format!("proxmox clone failed: {body}")));
                }
            }
        }

        // Start the VM / LXC
        let start_url = format!(
            "{}/nodes/{}/{}/{}/status/start",
            cfg.api_url, cfg.node, cfg.vm_type, cfg.vmid
        );
        let mut start_req = client.post(&start_url);
        if let Some(auth) = &cfg.auth_header {
            start_req = start_req.header("Authorization", auth);
        }
        let resp = start_req
            .send()
            .await
            .map_err(|e| HostError::Http(format!("proxmox start: {e}")))?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(HostError::Http(format!("proxmox start failed: {body}")));
        }

        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let cfg = Self::extract_pve_config(spec)?;
        let client = Self::build_pve_client(cfg.insecure_tls)?;

        let stop_url = format!(
            "{}/nodes/{}/{}/{}/status/shutdown",
            cfg.api_url, cfg.node, cfg.vm_type, cfg.vmid
        );
        let mut stop_req = client.post(&stop_url);
        if let Some(auth) = &cfg.auth_header {
            stop_req = stop_req.header("Authorization", auth);
        }
        let resp = stop_req
            .send()
            .await
            .map_err(|e| HostError::Http(format!("proxmox shutdown: {e}")))?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(HostError::Http(format!("proxmox shutdown failed: {body}")));
        }

        self.status(spec).await
    }

    async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let cfg = Self::extract_pve_config(spec)?;
        let client = Self::build_pve_client(cfg.insecure_tls)?;

        let status_url = format!(
            "{}/nodes/{}/{}/{}/status/current",
            cfg.api_url, cfg.node, cfg.vm_type, cfg.vmid
        );
        let mut req = client.get(&status_url);
        if let Some(auth) = &cfg.auth_header {
            req = req.header("Authorization", auth);
        }

        let (vm_running, vm_state_str) = match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let body: Value = resp.json().await.unwrap_or(Value::Null);
                let st = body
                    .pointer("/data/status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                (st == "running", st)
            }
            Ok(resp) => (false, format!("pve_http_{}", resp.status().as_u16())),
            Err(e) => (false, format!("pve_unreachable: {e}")),
        };

        let healthy = self
            .lockai
            .health_with_token(&spec.lockai_endpoint, spec.resolved_api_token())
            .await;

        Ok(HostRuntimeStatus {
            host_id: spec.id.clone(),
            provider: HostProviderKind::Proxmox,
            running: vm_running,
            lockai_healthy: healthy,
            endpoint: spec.lockai_endpoint.clone(),
            detail: Some(format!(
                "proxmox {}/{}/{} state={}",
                cfg.node, cfg.vm_type, cfg.vmid, vm_state_str
            )),
            checked_at: Utc::now(),
        })
    }
}
