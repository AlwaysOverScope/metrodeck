use std::collections::BTreeMap;
use std::time::Duration;

use metrodeck_protocol::LockAiPluginManifest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::validate::{
    read_response_json_capped, validate_lockai_endpoint, validate_path_id, verify_endpoint_dns,
    SafeDnsResolver, MAX_HTTP_BODY_BYTES,
};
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
    http_loopback: reqwest::Client,
}

impl LockAiClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .dns_resolver(SafeDnsResolver::arc())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .expect("lockai https reqwest client build");
        let http_loopback = reqwest::Client::builder()
            .dns_resolver(SafeDnsResolver::arc_loopback_only())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .expect("lockai loopback reqwest client build");
        Self {
            http,
            http_loopback,
        }
    }

    fn client_for_base(&self, base: &str) -> &reqwest::Client {
        if base.starts_with("http://") {
            &self.http_loopback
        } else {
            &self.http
        }
    }

    fn apply_bearer(
        req: reqwest::RequestBuilder,
        api_token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        if let Some(tok) = api_token.map(str::trim).filter(|s| !s.is_empty()) {
            req.bearer_auth(tok)
        } else {
            req
        }
    }

    pub async fn health(&self, endpoint: &str) -> bool {
        self.health_with_token(endpoint, None).await
    }

    pub async fn health_with_token(&self, endpoint: &str, api_token: Option<&str>) -> bool {
        let Ok(base) = validate_lockai_endpoint(endpoint) else {
            return false;
        };
        if verify_endpoint_dns(&base).await.is_err() {
            return false;
        }
        let url = format!("{base}/api/health");
        Self::apply_bearer(
            self.client_for_base(&base)
                .get(&url)
                .timeout(Duration::from_secs(3)),
            api_token,
        )
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
    }

    /// Hot-register `metrodeck` as a host-side plugin inside `lock-ai` (`POST /api/plugins`).
    pub async fn register_plugin(
        &self,
        endpoint: &str,
        manifest: &LockAiPluginManifest,
    ) -> HostResult<Value> {
        self.register_plugin_with_token(endpoint, manifest, None).await
    }

    pub async fn register_plugin_with_token(
        &self,
        endpoint: &str,
        manifest: &LockAiPluginManifest,
        api_token: Option<&str>,
    ) -> HostResult<Value> {
        let base = validate_lockai_endpoint(endpoint)?;
        verify_endpoint_dns(&base).await?;
        let url = format!("{base}/api/plugins");
        let resp = Self::apply_bearer(
            self.client_for_base(&base).post(&url).json(manifest),
            api_token,
        )
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
        if !status.is_success() {
            return Err(HostError::Http(format!("lock-ai HTTP {status}: {body}")));
        }
        Ok(body)
    }

    /// Create (or ensure) a `lock-ai` sandbox pod with a specific isolation driver (`bwrap`, `firecracker`, `qemu`).
    ///
    /// Optionally attaches isolated read-only credential mounts and environment variables
    /// from an authenticated `metrodeck` AI Provider Integration (never host OS user creds).
    pub async fn create_sandbox(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        driver: &str,
        seed_dir: Option<&str>,
        read_only_mounts: &[LockAiMount],
        extra_env: &BTreeMap<String, String>,
    ) -> HostResult<Value> {
        self.create_sandbox_with_token(
            endpoint,
            sandbox_id,
            driver,
            seed_dir,
            read_only_mounts,
            extra_env,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_sandbox_with_token(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        driver: &str,
        seed_dir: Option<&str>,
        read_only_mounts: &[LockAiMount],
        extra_env: &BTreeMap<String, String>,
        api_token: Option<&str>,
    ) -> HostResult<Value> {
        let base = validate_lockai_endpoint(endpoint)?;
        verify_endpoint_dns(&base).await?;
        let sandbox_id = validate_path_id("sandbox_id", sandbox_id)?;
        let url = format!("{base}/api/sandboxes");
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
        let resp = Self::apply_bearer(
            self.client_for_base(&base).post(&url).json(&payload),
            api_token,
        )
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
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
        self.create_session_with_token(
            endpoint,
            sandbox_id,
            agent_name,
            role,
            command,
            env,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_session_with_token(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        agent_name: &str,
        role: &str,
        command: &str,
        env: &BTreeMap<String, String>,
        api_token: Option<&str>,
    ) -> HostResult<Value> {
        let base = validate_lockai_endpoint(endpoint)?;
        verify_endpoint_dns(&base).await?;
        let sandbox_id = validate_path_id("sandbox_id", sandbox_id)?;
        let url = format!("{base}/api/sandboxes/{sandbox_id}/sessions");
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
        let resp = Self::apply_bearer(
            self.client_for_base(&base).post(&url).json(&payload),
            api_token,
        )
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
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
        self.send_session_input_with_token(endpoint, sandbox_id, session_id, input, None)
            .await
    }

    pub async fn send_session_input_with_token(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        session_id: &str,
        input: &str,
        api_token: Option<&str>,
    ) -> HostResult<Value> {
        let base = validate_lockai_endpoint(endpoint)?;
        verify_endpoint_dns(&base).await?;
        let sandbox_id = validate_path_id("sandbox_id", sandbox_id)?;
        let session_id = validate_path_id("session_id", session_id)?;
        let url = format!("{base}/api/sandboxes/{sandbox_id}/sessions/{session_id}/input");
        let resp = Self::apply_bearer(
            self.client_for_base(&base)
                .post(&url)
                .json(&json!({ "input": input })),
            api_token,
        )
        .send()
        .await
        .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
        if !status.is_success() {
            return Err(HostError::Http(format!(
                "lock-ai send_session_input HTTP {status}: {body}"
            )));
        }
        Ok(body)
    }

    /// Approve or deny a pending `lock-ai` sandbox agent request
    /// (`POST /api/sandboxes/{sandbox_id}/requests/{request_id}/{approve|deny}`).
    #[allow(clippy::too_many_arguments)]
    pub async fn decide_request(
        &self,
        endpoint: &str,
        sandbox_id: &str,
        request_id: &str,
        approve: bool,
        actor: &str,
        note: &str,
        ttl_seconds: Option<u64>,
        api_token: Option<&str>,
    ) -> HostResult<Value> {
        let base = validate_lockai_endpoint(endpoint)?;
        verify_endpoint_dns(&base).await?;
        let sandbox_id = validate_path_id("sandbox_id", sandbox_id)?;
        let request_id = validate_path_id("request_id", request_id)?;
        let action = if approve { "approve" } else { "deny" };
        let url = format!("{base}/api/sandboxes/{sandbox_id}/requests/{request_id}/{action}");
        let mut payload = json!({
            "actor": actor,
            "note": note,
        });
        if let Some(ttl) = ttl_seconds {
            payload["ttl_seconds"] = json!(ttl);
        }
        let resp = Self::apply_bearer(
            self.client_for_base(&base).post(&url).json(&payload),
            api_token,
        )
            .send()
            .await
            .map_err(|e| HostError::Http(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body: Value = read_response_json_capped(resp, MAX_HTTP_BODY_BYTES).await;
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
