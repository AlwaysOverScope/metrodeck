use anyhow::{Context, Result, bail};
use reqwest::Client;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use crate::{InfraTelemetryIngest, ToolManifest};

/// Default base URL for the local `metrodeck` core daemon.
pub const DEFAULT_CORE_URL: &str = "http://127.0.0.1:8420";

/// Default upper bound for reading HTTP response bodies in SDK/provider clients (2 MiB).
pub const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_link_local()
        || ip == Ipv4Addr::new(100, 100, 100, 200)
        || octets[0] == 0
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || ip.is_multicast()
        || ip.is_broadcast()
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return true;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    // ::ffff:0:0:0/96 (RFC 2765 SIIT)
    if segs[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    // ::/96 (deprecated IPv4-compatible IPv6; allow ::1)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() {
        return true;
    }
    // 64:ff9b::/96 & 64:ff9b:1::/48 (NAT64)
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && (segs[2..6] == [0, 0, 0, 0] || segs[2] == 0x0001)
    {
        return true;
    }
    // 2001:0000::/32 (Teredo)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // 2002::/16 (6to4)
    if segs[0] == 0x2002 {
        return true;
    }
    false
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_host_str(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    ) {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return is_blocked_ip(ip);
    }
    false
}

/// Returns `true` if `host` is a literal loopback hostname or loopback IP address.
pub fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    unbracketed
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// DNS-pinning `reqwest::dns::Resolve` implementation that blocks cloud metadata, link-local,
/// NAT64, Teredo, 6to4, and RFC 2765 addresses right before dialing (preventing DNS rebinding).
#[derive(Debug, Clone, Default)]
pub struct SafeDnsResolver {
    loopback_only: bool,
}

impl SafeDnsResolver {
    pub fn new() -> Self {
        Self {
            loopback_only: false,
        }
    }

    pub fn loopback_only() -> Self {
        Self {
            loopback_only: true,
        }
    }

    pub fn arc() -> Arc<Self> {
        Arc::new(Self::new())
    }

    pub fn arc_loopback_only() -> Arc<Self> {
        Arc::new(Self::loopback_only())
    }
}

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let loopback_only = self.loopback_only;
        Box::pin(async move {
            if is_blocked_host_str(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("blocked host '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let unbracketed = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(&host);
            let addrs: Vec<SocketAddr> = if let Ok(ip) = unbracketed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((unbracketed, 0))
                    .await
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                    .collect()
            };
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS returned no addresses for '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                let ip = addr.ip();
                if is_blocked_ip(ip) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("host '{host}' resolved to blocked address '{ip}'"),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
                if loopback_only && !ip.is_loopback() {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("HTTP host '{host}' resolved to non-loopback address '{ip}'"),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Validate an outbound HTTP/HTTPS URL against SSRF, embedded credentials, fragments, and
/// cleartext credential transmission over non-loopback `http://`.
pub fn validate_outbound_url(
    raw: &str,
    require_https_for_non_loopback: bool,
    reject_query: bool,
) -> Result<String> {
    let parsed = reqwest::Url::parse(raw.trim()).context("invalid outbound URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("unsupported URL scheme '{}'", parsed.scheme());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("outbound URL must not contain embedded credentials");
    }
    if parsed.fragment().is_some() {
        bail!("outbound URL must not contain a fragment");
    }
    if reject_query && parsed.query().is_some() {
        bail!("outbound base URL must not contain a query string");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("outbound URL missing host"))?;
    if is_blocked_host_str(host) {
        bail!("outbound host '{host}' is blocked (metadata/link-local/reserved)");
    }
    if require_https_for_non_loopback && parsed.scheme() != "https" && !is_loopback_host(host) {
        bail!(
            "non-loopback endpoint '{host}' must use https:// when API credentials are configured"
        );
    }
    Ok(parsed.as_str().to_string())
}

/// Build an SSRF-hardened `reqwest::Client` with redirect disabling and DNS-pinning resolution.
pub fn build_safe_http_client(timeout: Duration, loopback_only: bool) -> Result<Client> {
    let resolver = if loopback_only {
        SafeDnsResolver::arc_loopback_only()
    } else {
        SafeDnsResolver::arc()
    };
    Client::builder()
        .dns_resolver(resolver)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .context("build safe reqwest HTTP client")
}

/// Read an HTTP response body into UTF-8 text with a strict upper byte cap.
pub async fn read_response_text_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("read HTTP response chunk")? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            bail!("HTTP response exceeded maximum allowed size of {max_bytes} bytes");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn default_http_client() -> Result<Client> {
    build_safe_http_client(Duration::from_secs(10), false)
}

/// Register a single tool manifest with `metrodeck` (`POST <core_url>/api/v1/tools`).
pub async fn register_tool(core_url: &str, manifest: &ToolManifest) -> Result<Value> {
    let client = default_http_client()?;
    register_tool_with_client(&client, core_url, manifest).await
}

/// Register a batch of tool manifests with `metrodeck` (`POST <core_url>/api/v1/tools`).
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
    let has_auth_token = manifest
        .auth_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|t| !t.is_empty());
    let base = validate_outbound_url(core_url, has_auth_token, true)?;
    let url = format!("{}/api/v1/tools", base.trim_end_matches('/'));
    let loopback_client;
    let active_client = if has_auth_token && base.starts_with("http://") {
        loopback_client = build_safe_http_client(Duration::from_secs(10), true)?;
        &loopback_client
    } else {
        client
    };
    let resp = active_client
        .post(&url)
        .json(manifest)
        .send()
        .await
        .with_context(|| format!("POST {url} for tool '{}'", manifest.name))?;

    let status = resp.status();
    let body_text = read_response_text_capped(resp, MAX_HTTP_RESPONSE_BYTES)
        .await
        .unwrap_or_default();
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

/// Push infrastructure or UPS telemetry to `metrodeck` (`POST <core_url>/api/v1/infra/telemetry`).
pub async fn push_infra_telemetry(
    core_url: &str,
    payload: &InfraTelemetryIngest,
) -> Result<Value> {
    let base = validate_outbound_url(core_url, false, true)?;
    let client = default_http_client()?;
    let url = format!("{}/api/v1/infra/telemetry", base.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .json(payload)
        .send()
        .await
        .with_context(|| format!("POST {url} for node '{}'", payload.node_id))?;

    let status = resp.status();
    let body_text = read_response_text_capped(resp, MAX_HTTP_RESPONSE_BYTES)
        .await
        .unwrap_or_default();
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
    let base = match validate_outbound_url(endpoint, false, true) {
        Ok(b) => b,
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
    let url = format!("{}/health", base.trim_end_matches('/'));
    let client = match build_safe_http_client(Duration::from_secs(3), false) {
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
            let body = read_response_text_capped(resp, 256 * 1024)
                .await
                .unwrap_or_default();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_url_validator_blocks_ssrf_and_cleartext_secrets() {
        assert!(validate_outbound_url("https://api.example.com/hook", true, false).is_ok());
        assert!(validate_outbound_url("http://127.0.0.1:8000/v1", true, false).is_ok());
        assert!(validate_outbound_url("http://remote.example.com/v1", true, false).is_err());
        assert!(validate_outbound_url("https://169.254.169.254/latest", false, false).is_err());
        assert!(validate_outbound_url("https://[2001:0000:4136:e378::1]/v1", false, false).is_err());
        assert!(validate_outbound_url("https://[::ffff:0:169.254.169.254]/v1", false, false).is_err());
        assert!(validate_outbound_url("https://user:pass@example.com/v1", false, false).is_err());
        assert!(validate_outbound_url("https://example.com/v1#frag", false, false).is_err());
    }

    #[tokio::test]
    async fn register_tool_rejects_cleartext_http_to_non_loopback_when_auth_token_set() {
        use crate::{DeclaredPermissions, PolicyEffect, ToolTransport};

        let manifest = ToolManifest {
            name: "test.tool".into(),
            provider_id: "test-provider".into(),
            version: "0.1.0".into(),
            category: "test".into(),
            description: "test".into(),
            args_hint: "{}".into(),
            transport: ToolTransport::Http,
            endpoint: "http://127.0.0.1:9999".into(),
            args: Vec::new(),
            auth_token: Some("secret-bearer-token".into()),
            timeout_ms: 5_000,
            default_effect: PolicyEffect::Deny,
            expose_to_lockai: false,
            declared_permissions: DeclaredPermissions::default(),
            review_workflow: None,
            compatibility: Default::default(),
            enabled: false,
            metadata: Default::default(),
            registered_at: chrono::Utc::now(),
        };

        let err = register_tool("http://remote-core.example.com:8420", &manifest)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("must use https://"),
            "unexpected error: {err}"
        );
    }
}
