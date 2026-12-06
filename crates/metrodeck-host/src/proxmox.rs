use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;

use crate::validate::{
    read_response_json_capped, read_response_text_capped, validate_https_endpoint,
    validate_pve_node, validate_pve_vm_type, validate_pve_vmid,
    validate_secret_env_name_with_prefixes, verify_endpoint_dns, SafeDnsResolver,
    MAX_ERROR_BODY_BYTES, MAX_HTTP_BODY_BYTES,
};
use crate::{HostError, HostProvider, HostResult, LockAiClient};

const PVE_SECRET_ENV_PREFIXES: &[&str] = &["PVE_", "PROXMOX_"];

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
            .dns_resolver(SafeDnsResolver::arc())
            .danger_accept_invalid_certs(insecure_tls)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| HostError::Http(e.to_string()))
    }

    fn extract_pve_config(spec: &HostSpec) -> HostResult<PveConfig> {
        let raw_api_url = spec
            .config
            .get("api_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| HostError::Config("proxmox requires config.api_url".into()))?;
        let api_url = validate_https_endpoint(raw_api_url)?;
        let node = validate_pve_node(
            spec.config
                .get("node")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HostError::Config("proxmox requires config.node".into()))?,
        )?
        .to_string();
        let vmid_val = spec
            .config
            .get("vmid")
            .ok_or_else(|| HostError::Config("proxmox requires config.vmid".into()))?;
        let vmid = validate_pve_vmid(vmid_val, "vmid")?;
        let vm_type = validate_pve_vm_type(
            spec.config
                .get("vm_type")
                .and_then(|v| v.as_str())
                .unwrap_or("qemu"),
        )?
        .to_string();
        let template_vmid = match spec.config.get("template_vmid") {
            Some(v) if !v.is_null() => Some(validate_pve_vmid(v, "template_vmid")?),
            _ => None,
        };
        let token_id = spec
            .config
            .get("token_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if token_id.chars().any(|c| c.is_control()) {
            return Err(HostError::Config(
                "invalid proxmox token_id: control characters not allowed".into(),
            ));
        }
        let token_secret = match spec
            .config
            .get("token_secret_env")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(env_name) => {
                let valid_env =
                    validate_secret_env_name_with_prefixes(env_name, PVE_SECRET_ENV_PREFIXES)?;
                std::env::var(valid_env).unwrap_or_default()
            }
            None => String::new(),
        };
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
        verify_endpoint_dns(&cfg.api_url).await?;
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
                    let body = read_response_text_capped(resp, MAX_ERROR_BODY_BYTES).await;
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
            let body = read_response_text_capped(resp, MAX_ERROR_BODY_BYTES).await;
            return Err(HostError::Http(format!("proxmox start failed: {body}")));
        }

        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let cfg = Self::extract_pve_config(spec)?;
        verify_endpoint_dns(&cfg.api_url).await?;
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
            let body = read_response_text_capped(resp, MAX_ERROR_BODY_BYTES).await;
            return Err(HostError::Http(format!("proxmox shutdown failed: {body}")));
        }

        self.status(spec).await
    }

    async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let cfg = Self::extract_pve_config(spec)?;
        verify_endpoint_dns(&cfg.api_url).await?;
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
                let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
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
