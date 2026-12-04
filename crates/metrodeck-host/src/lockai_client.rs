use std::collections::BTreeMap;
use std::time::Duration;

use metrodeck_protocol::LockAiPluginManifest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{HostError, HostResult};

/// Read-only mount specification forwarded to `lock-ai` (`runtime.Mount`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiMount {
    pub source: String,
    pub target: String,
}

/// HTTP client for interacting with any `lock-ai` host daemon (`127.0.0.1:7700` or remote VM).
#[derive(Clone)]
pub struct LockAiClient {
    http: reqwest::Client,
}

impl LockAiClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http }
    }

    pub async fn health(&self, endpoint: &str) -> bool {
        let url = format!("{}/api/health", endpoint.trim_end_matches('/'));
        self.http
            .get(&url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    /// Hot-register `auto-entity` as a host-side plugin inside `lock-ai` (`POST /api/plugins`).
    pub async fn register_plugin(
        &self,
        endpoint: &str,
        manifest: &LockAiPluginManifest,
    ) -> HostResult<Value> {
        let url = format!("{}/api/plugins", endpoint.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .json(manifest)
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(HostError::Http(format!("lock-ai HTTP {status}: {body}")));
        }
        Ok(body)
    }

    /// Create (or ensure) a `lock-ai` sandbox pod with a specific isolation driver (`bwrap`, `firecracker`, `qemu`).
    ///
    /// Optionally attaches isolated read-only credential mounts and environment variables
    /// from an authenticated `auto-entity` AI Provider Integration (never host OS user creds).
    pub async fn create_sandbox(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        driver: &str,
        seed_dir: Option<&str>,
        read_only_mounts: &[LockAiMount],
        extra_env: &BTreeMap<String, String>,
    ) -> HostResult<Value> {
        let url = format!("{}/api/sandboxes", endpoint.trim_end_matches('/'));
        let mut payload = json!({
            "id": sandbox_id,
            "name": sandbox_id,
            "driver": driver,
            "seed_dir": seed_dir.unwrap_or(""),
        });
        if !read_only_mounts.is_empty() {
            payload["read_only_mounts"] = serde_json::to_value(read_only_mounts).unwrap_or(Value::Null);
        }
        if !extra_env.is_empty() {
            payload["extra_env"] = serde_json::to_value(extra_env).unwrap_or(Value::Null);
        }
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(HostError::Http(format!(
                "lock-ai create_sandbox HTTP {status}: {body}"
            )));
        }
        Ok(body)
    }

    /// Spawn an interactive agent shell session (e.g., `agy`, `claude`, `codex`) inside a `lock-ai` sandbox,
    /// injecting the isolated provider integration environment variables.
    pub async fn create_session(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        agent_name: &str,
        role: &str,
        command: &str,
        env: &BTreeMap<String, String>,
    ) -> HostResult<Value> {
        let url = format!(
            "{}/api/sandboxes/{sandbox_id}/sessions",
            endpoint.trim_end_matches('/')
        );
        let cmd_vec: Vec<&str> = command.split_whitespace().collect();
        let mut payload = json!({
            "name": agent_name,
            "agent_name": agent_name,
            "role": role,
            "cmd": if cmd_vec.is_empty() { vec![command] } else { cmd_vec },
        });
        if !env.is_empty() {
            payload["env"] = serde_json::to_value(env).unwrap_or(Value::Null);
        }
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(HostError::Http(format!(
                "lock-ai create_session HTTP {status}: {body}"
            )));
        }
        Ok(body)
    }

    /// Send a prompt/input line to an active `lock-ai` agent session.
    pub async fn send_session_input(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        session_id: &str,
        input: &str,
    ) -> HostResult<Value> {
        let url = format!(
            "{}/api/sandboxes/{sandbox_id}/sessions/{session_id}/input",
            endpoint.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({ "input": input }))
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(HostError::Http(format!(
                "lock-ai send_session_input HTTP {status}: {body}"
            )));
        }
        Ok(body)
    }

    /// Approve or deny a pending `lock-ai` sandbox agent request (injects live TTL `TempGrant` on approval).
    pub async fn decide_request(
        &self,
        endpoint: &str,
        request_id: &str,
        approve: bool,
        note: &str,
        ttl_seconds: Option<u64>,
    ) -> HostResult<Value> {
        let action = if approve { "approve" } else { "deny" };
        let url = format!(
            "{}/api/requests/{request_id}/{action}",
            endpoint.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "note": note,
                "ttl_seconds": ttl_seconds,
            }))
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(HostError::Http(format!(
                "lock-ai decide_request HTTP {status}: {body}"
            )));
        }
        Ok(body)
    }
}

impl Default for LockAiClient {
    fn default() -> Self {
        Self::new()
    }
}
