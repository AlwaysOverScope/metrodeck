use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value};

use crate::{HostError, HostProvider, HostResult, LockAiClient};

/// DigitalOcean Droplet host provider for running `lock-ai` remotely in the cloud.
///
/// Expected `spec.config` fields:
/// - `droplet_id`: existing Droplet ID (integer or string) to power on / power off / inspect
/// - `token_env`: env var holding the DigitalOcean API token (default: `"DO_API_TOKEN"`; never stored in SQLite!)
/// - `region`: optional region slug (e.g. `"nyc3"`, `"sfo3"`) for provisioning metadata
/// - `size`: optional droplet size slug (e.g. `"s-2vcpu-4gb"`)
/// - `image`: optional image slug (default: `"ubuntu-24-04-x64"`)
pub struct DigitalOceanProvider {
    lockai: LockAiClient,
    http: reqwest::Client,
}

impl DigitalOceanProvider {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            lockai: LockAiClient::new(),
            http,
        }
    }

    fn resolve_token(spec: &HostSpec) -> Option<String> {
        let env_name = spec
            .config
            .get("token_env")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("DO_API_TOKEN");
        std::env::var(env_name).ok().filter(|s| !s.trim().is_empty())
    }

    fn droplet_id(spec: &HostSpec) -> Option<String> {
        spec.config.get("droplet_id").and_then(|v| {
            v.as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .map(String::from)
                .or_else(|| v.as_u64().filter(|n| *n > 0).map(|n| n.to_string()))
        })
    }

    async fn send_action(&self, spec: &HostSpec, action_type: &str) -> HostResult<()> {
        let token = Self::resolve_token(spec).ok_or_else(|| {
            HostError::Config(
                "DigitalOcean API token not set in environment (default: DO_API_TOKEN)".into(),
            )
        })?;
        let droplet_id = Self::droplet_id(spec).ok_or_else(|| {
            HostError::Config("DigitalOcean host requires config.droplet_id".into())
        })?;

        let url = format!("https://api.digitalocean.com/v2/droplets/{droplet_id}/actions");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .json(&json!({ "type": action_type }))
            .send()
            .await
            .map_err(|e| HostError::Http(format!("DigitalOcean {action_type}: {e}")))?;

        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(HostError::Http(format!(
                "DigitalOcean {action_type} failed: {body}"
            )));
        }
        Ok(())
    }
}

impl Default for DigitalOceanProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HostProvider for DigitalOceanProvider {
    fn kind(&self) -> HostProviderKind {
        HostProviderKind::DigitalOcean
    }

    async fn spin_up(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.send_action(spec, "power_on").await?;
        self.status(spec).await
    }

    async fn spin_down(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        self.send_action(spec, "shutdown").await?;
        self.status(spec).await
    }

    async fn status(&self, spec: &HostSpec) -> HostResult<HostRuntimeStatus> {
        let healthy = self
            .lockai
            .health_with_token(&spec.lockai_endpoint, spec.resolved_api_token())
            .await;
        let region = spec
            .config
            .get("region")
            .and_then(|v| v.as_str())
            .unwrap_or("cloud");

        let (running, detail) = match (Self::resolve_token(spec), Self::droplet_id(spec)) {
            (Some(token), Some(id)) => {
                let url = format!("https://api.digitalocean.com/v2/droplets/{id}");
                match self.http.get(&url).bearer_auth(token).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let body: Value = resp.json().await.unwrap_or(Value::Null);
                        let st = body
                            .pointer("/droplet/status")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown");
                        (
                            st == "active",
                            format!("digitalocean droplet #{id} ({region}) status={st}"),
                        )
                    }
                    Ok(resp) => (
                        healthy,
                        format!("digitalocean api http {} ({region})", resp.status().as_u16()),
                    ),
                    Err(e) => (healthy, format!("digitalocean api unreachable: {e}")),
                }
            }
            _ => (
                healthy,
                format!(
                    "digitalocean ({region}) {}",
                    if healthy {
                        "lock-ai healthy"
                    } else {
                        "lock-ai unreachable"
                    }
                ),
            ),
        };

        Ok(HostRuntimeStatus {
            host_id: spec.id.clone(),
            provider: HostProviderKind::DigitalOcean,
            running,
            lockai_healthy: healthy,
            endpoint: spec.lockai_endpoint.clone(),
            detail: Some(detail),
            checked_at: Utc::now(),
        })
    }
}
