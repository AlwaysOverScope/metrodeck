use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use crate::{InfraTelemetryIngest, ToolManifest};

/// Default base URL for the local `auto-entity` core daemon.
pub const DEFAULT_CORE_URL: &str = "http://127.0.0.1:8420";

fn default_http_client() -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .context("build reqwest HTTP client")
}

/// Register a single tool manifest with `auto-entity` (`POST <core_url>/api/v1/tools`).
pub async fn register_tool(core_url: &str, manifest: &ToolManifest) -> Result<Value> {
    let client = default_http_client()?;
    register_tool_with_client(&client, core_url, manifest).await
}

/// Register a batch of tool manifests with `auto-entity` (`POST <core_url>/api/v1/tools`).
pub async fn register_tools(core_url: &str, manifests: &[ToolManifest]) -> Result<Vec<Value>> {
    let client = default_http_client()?;
    let mut results = Vec::with_capacity(manifests.len());
    for manifest in manifests {
        let resp = register_tool_with_client(&client, core_url, manifest).await?;
        results.push(resp);
    }
    Ok(results)
}

async fn register_tool_with_client(
    client: &Client,
    core_url: &str,
    manifest: &ToolManifest,
) -> Result<Value> {
    let url = format!("{}/api/v1/tools", core_url.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .json(manifest)
        .send()
        .await
        .with_context(|| format!("POST {url} for tool '{}'", manifest.name))?;

    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "failed to register tool '{}' at {url}: HTTP {status}: {body_text}",
            manifest.name
        );
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .unwrap_or_else(|_| serde_json::json!({ "ok": true, "raw": body_text }));
    Ok(parsed)
}

/// Push infrastructure or UPS telemetry to `auto-entity` (`POST <core_url>/api/v1/infra/telemetry`).
pub async fn push_infra_telemetry(
    core_url: &str,
    payload: &InfraTelemetryIngest,
) -> Result<Value> {
    let client = default_http_client()?;
    let url = format!("{}/api/v1/infra/telemetry", core_url.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .json(payload)
        .send()
        .await
        .with_context(|| format!("POST {url} for node '{}'", payload.node_id))?;

    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "failed to push telemetry for '{}' to {url}: HTTP {status}: {body_text}",
            payload.node_id
        );
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .unwrap_or_else(|_| serde_json::json!({ "ok": true, "raw": body_text }));
    Ok(parsed)
}

/// Result of checking a service's `/health` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceHealthCheck {
    pub name: String,
    pub endpoint: String,
    pub reachable: bool,
    pub status_code: Option<u16>,
    pub detail: Option<Value>,
    pub error: Option<String>,
}

/// Probe `<endpoint>/health` and return structured reachability information.
pub async fn check_health(name: impl Into<String>, endpoint: &str) -> ServiceHealthCheck {
    let name = name.into();
    let url = format!("{}/health", endpoint.trim_end_matches('/'));
    let client = match Client::builder().timeout(Duration::from_secs(3)).build() {
        Ok(c) => c,
        Err(e) => {
            return ServiceHealthCheck {
                name,
                endpoint: endpoint.to_string(),
                reachable: false,
                status_code: None,
                detail: None,
                error: Some(e.to_string()),
            };
        }
    };

    match client.get(&url).send().await {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&body).ok();
            ServiceHealthCheck {
                name,
                endpoint: endpoint.to_string(),
                reachable: status.is_success(),
                status_code: Some(status.as_u16()),
                detail,
                error: if status.is_success() {
                    None
                } else {
                    Some(format!("HTTP {status}: {body}"))
                },
            }
        }
        Err(e) => ServiceHealthCheck {
            name,
            endpoint: endpoint.to_string(),
            reachable: false,
            status_code: None,
            detail: None,
            error: Some(e.to_string()),
        },
    }
}
