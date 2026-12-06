use std::time::Duration;

use metrodeck_protocol::{HostProviderKind, HostRuntimeStatus, HostSpec};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value};

use crate::validate::{
    read_response_json_capped, read_response_text_capped, validate_secret_env_name_with_prefixes,
    SafeDnsResolver, MAX_ERROR_BODY_BYTES, MAX_HTTP_BODY_BYTES,
};
use crate::{HostError, HostProvider, HostResult, LockAiClient};

const DO_SECRET_ENV_PREFIXES: &[&str] = &["DO_", "DIGITALOCEAN_"];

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
            .dns_resolver(SafeDnsResolver::arc())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .expect("digitalocean reqwest client build");
        Self {
            lockai: LockAiClient::new(),
            http,
        }
    }

    fn resolve_token(spec: &HostSpec) -> HostResult<Option<String>> {
        let env_name = spec
            .config
            .get("token_env")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("DO_API_TOKEN");
        let valid_env = validate_secret_env_name_with_prefixes(env_name, DO_SECRET_ENV_PREFIXES)?;
        Ok(std::env::var(valid_env)
            .ok()
            .filter(|s| !s.trim().is_empty()))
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
        let token = Self::resolve_token(spec)?.ok_or_else(|| {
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
            let body = read_response_text_capped(resp, MAX_ERROR_BODY_BYTES).await;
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

        let token_opt = Self::resolve_token(spec)?;
        let (running, detail) = match (token_opt, Self::droplet_id(spec)) {
            (Some(token), Some(id)) => {
                let url = format!("https://api.digitalocean.com/v2/droplets/{id}");
                match self.http.get(&url).bearer_auth(token).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_do_spec(token_env: Option<&str>) -> HostSpec {
        let config = match token_env {
            Some(env_name) => json!({ "token_env": env_name }),
            None => json!({}),
        };
        HostSpec {
            id: "do-test".into(),
            name: "DO Test".into(),
            provider: HostProviderKind::DigitalOcean,
            lockai_endpoint: "https://10.20.0.10:7700".into(),
            api_token: None,
            default_driver: "bwrap".into(),
            multi_tenant_vm: false,
            config,
        }
    }

    #[test]
    fn resolve_token_rejects_non_do_env_vars() {
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(Some("METRODECK_VAULT_PASSPHRASE"))).is_err());
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(Some("METRODECK_API_TOKEN"))).is_err());
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(Some("AWS_SECRET_ACCESS_KEY"))).is_err());
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(Some("PVE_TOKEN"))).is_err());

        // Allowed prefixes pass validation (Ok(None) if unset in test env)
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(None)).is_ok());
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(Some("DO_API_TOKEN"))).is_ok());
        assert!(DigitalOceanProvider::resolve_token(&make_do_spec(Some("DIGITALOCEAN_TOKEN"))).is_ok());
    }
}
