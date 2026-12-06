use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;

use crate::validate::{
    read_response_text_capped, validate_https_endpoint, validate_secret_env_name_with_prefixes,
    verify_endpoint_dns, SafeDnsResolver, MAX_ERROR_BODY_BYTES,
};
use crate::{HostError, HostProvider, HostResult, LockAiClient};

const CLOUD_SECRET_ENV_PREFIXES: &[&str] = &["CLOUD_"];

/// Generic external Cloud VM host provider (Hetzner, Vultr, Linode, AWS, GCP, Fly, or custom).
///
/// Supports optional lifecycle webhook endpoints in `spec.config`:
/// - `vendor`: display vendor name (e.g. `"hetzner"`, `"aws"`, `"vultr"`, `"gcp"`)
/// - `region`: cloud region (e.g. `"us-east-1"`, `"fsn1"`)
/// - `spin_up_webhook`: optional HTTP POST URL to start/provision the VM
/// - `spin_down_webhook`: optional HTTP POST URL to stop/suspend the VM
/// - `token_env`: optional env var name for Bearer auth on lifecycle webhooks
pub struct CloudVmProvider {
    lockai: LockAiClient,
    http: reqwest::Client,
}

impl CloudVmProvider {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .dns_resolver(SafeDnsResolver::arc())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .expect("cloud_vm reqwest client build");
        Self {
            lockai: LockAiClient::new(),
            http,
        }
    }

    async fn call_webhook(&self, spec: &HostSpec, key: &str) -> HostResult<()> {
        let Some(raw_url) = spec.config.get(key).and_then(|v| v.as_str()) else {
            return Ok(());
        };
        if raw_url.trim().is_empty() {
            return Ok(());
        }
        let url = validate_https_endpoint(raw_url)?;
        verify_endpoint_dns(&url).await?;
        let mut req = self.http.post(&url).json(&json!({
            "host_id": spec.id,
            "name": spec.name,
            "action": key,
        }));
        if let Some(env_name) = spec
            .config
            .get("token_env")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let valid_env =
                validate_secret_env_name_with_prefixes(env_name, CLOUD_SECRET_ENV_PREFIXES)?;
            if let Ok(tok) = std::env::var(valid_env) {
                if !tok.trim().is_empty() {
                    req = req.bearer_auth(tok);
                }
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| HostError::Http(format!("cloud_vm {key} webhook: {e}")))?;
        if !resp.status().is_success() {
            let body = read_response_text_capped(resp, MAX_ERROR_BODY_BYTES).await;
            return Err(HostError::Http(format!("cloud_vm {key} failed: {body}")));
        }
        Ok(())
    }
}

impl Default for CloudVmProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HostProvider for CloudVmProvider {
    fn kind(&self) -> HostProviderKind {
        HostProviderKind::CloudVm
    }

    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.call_webhook(spec, "spin_up_webhook").await?;
        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.call_webhook(spec, "spin_down_webhook").await?;
        self.status(spec).await
    }

    async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let healthy = self
            .lockai
            .health_with_token(&spec.lockai_endpoint, spec.resolved_api_token())
            .await;
        let vendor = spec
            .config
            .get("vendor")
            .and_then(|v| v.as_str())
            .unwrap_or("cloud");
        let region = spec
            .config
            .get("region")
            .and_then(|v| v.as_str())
            .unwrap_or("remote");

        Ok(HostRuntimeStatus {
            host_id: spec.id.clone(),
            provider: HostProviderKind::CloudVm,
            running: healthy,
            lockai_healthy: healthy,
            endpoint: spec.lockai_endpoint.clone(),
            detail: Some(format!(
                "{vendor} ({region}) — {}",
                if healthy {
                    "lock-ai healthy"
                } else {
                    "lock-ai unreachable"
                }
            )),
            checked_at: Utc::now(),
        })
    }
}
