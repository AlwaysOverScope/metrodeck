//! Clawtree alternative view and bidirectional session bridge.
//!
//! Lets operators view and message coding-agent sessions (`agy`, `claude`, `codex`)
//! both through `metrodeck`'s primary app/dashboard AND via Clawtree as an alternative view.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use metrodeck_protocol::{
    ClawtreeSendRequest, ClawtreeSendResponse, ClawtreeSession, ClawtreeStatus, EntityStatus,
};
use metrodeck_store::Store;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::json;

const MAX_EXTERNAL_SESSIONS: usize = 256;
const MAX_EXTERNAL_BODY_BYTES: usize = 2 * 1024 * 1024;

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
    // ::ffff:0:0:0/96 (RFC 2765 SIIT IPv4-translated IPv6)
    if segs[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() {
        return true;
    }
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && (segs[2..6] == [0, 0, 0, 0] || segs[2] == 0x0001)
    {
        return true;
    }
    // 2001:0000::/32 (Teredo tunneling)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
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

/// Validate an external Clawtree bridge base URL (no query/fragment, no embedded creds,
/// blocks cloud metadata / link-local / NAT64 / tunneling IPs).
pub fn validate_external_endpoint(raw: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| format!("invalid clawtree external_endpoint URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported clawtree external_endpoint scheme '{}'",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("clawtree external_endpoint must not contain embedded credentials".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("clawtree external_endpoint must not contain a query string or fragment".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "clawtree external_endpoint missing host".to_string())?;
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    ) {
        return Err(format!(
            "clawtree external_endpoint host '{host}' is blocked (metadata host)"
        ));
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(format!(
                "clawtree external_endpoint host '{host}' is blocked (metadata/reserved IP)"
            ));
        }
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

async fn verify_external_endpoint_dns(raw: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(raw.trim()).map_err(|e| format!("invalid URL: {e}"))?;
    let host = parsed.host_str().ok_or_else(|| "missing host".to_string())?;
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(format!("blocked IP '{ip}'"));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((unbracketed, port))
        .await
        .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("DNS returned no addresses for '{host}'"));
    }
    for addr in addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(format!(
                "clawtree external_endpoint host '{host}' resolved to blocked IP '{}'",
                addr.ip()
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct ClawtreeSafeDnsResolver;

impl Resolve for ClawtreeSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let lower = host.trim_end_matches('.').to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
            ) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("blocked metadata host '{host}'"),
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
                if is_blocked_ip(addr.ip()) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("clawtree host '{host}' resolved to blocked IP '{}'", addr.ip()),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[derive(Clone)]
pub struct ClawtreeBridge {
    store: Store,
    /// Optional external Clawtree HTTP/bridge endpoint if Clawtree daemon is running alongside.
    external_endpoint: Option<String>,
    http: reqwest::Client,
}

impl ClawtreeBridge {
    pub fn new(store: Store, external_endpoint: Option<String>) -> Self {
        let validated_endpoint = external_endpoint.and_then(|raw| match validate_external_endpoint(&raw) {
            Ok(valid) => Some(valid),
            Err(reason) => {
                tracing::warn!(endpoint = %raw, %reason, "rejecting unsafe clawtree external_endpoint");
                None
            }
        });
        Self {
            store,
            external_endpoint: validated_endpoint,
            http: reqwest::Client::builder()
                .dns_resolver(Arc::new(ClawtreeSafeDnsResolver))
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()
                .expect("clawtree reqwest client build"),
        }
    }

    /// Map an `metrodeck` `EntityStatus` to Clawtree's canonical status enum.
    pub fn map_status(status: EntityStatus) -> ClawtreeStatus {
        match status {
            EntityStatus::Working | EntityStatus::Provisioning => ClawtreeStatus::Working,
            EntityStatus::WaitingOnSubagents => ClawtreeStatus::WaitingOnSubagents,
            EntityStatus::NeedsInput => ClawtreeStatus::NeedsInput,
            EntityStatus::Idle | EntityStatus::Active | EntityStatus::Unknown => ClawtreeStatus::Idle,
            EntityStatus::Degraded | EntityStatus::Stopped | EntityStatus::Error => {
                ClawtreeStatus::NeedsInput
            }
        }
    }

    /// List all agent sessions in Clawtree-compatible view format, merging `metrodeck`
    /// managed agent shells with any live sessions reported by an external Clawtree bridge.
    pub async fn list_sessions(&self) -> Vec<ClawtreeSession> {
        let mut sessions = Vec::new();

        if let Ok(managed) = self.store.list_agent_sessions() {
            for spec in managed {
                let unique_session_key = spec.entity_id.clone();
                let display_name = if !spec.name.trim().is_empty() {
                    Some(spec.name.clone())
                } else {
                    self.store
                        .get_entity(&spec.entity_id)
                        .ok()
                        .map(|e| e.name)
                };
                let folder = spec
                    .project_id
                    .as_deref()
                    .and_then(|pid| self.store.get_project(pid).ok())
                    .and_then(|p| p.workspace_seed)
                    .unwrap_or_else(|| "/workspace".into());

                sessions.push(ClawtreeSession {
                    name: unique_session_key,
                    nickname: display_name,
                    agent: spec.runtime.default_command().to_string(),
                    folder,
                    status: Self::map_status(spec.status),
                    entity_id: Some(spec.entity_id),
                    project_id: spec.project_id,
                });
            }
        }

        // Optionally merge live sessions from an external Clawtree bridge if configured.
        if let Some(ep) = &self.external_endpoint {
            if let Ok(valid_ep) = validate_external_endpoint(ep) {
                if verify_external_endpoint_dns(&valid_ep).await.is_ok() {
                    let url = format!("{valid_ep}/sessions");
                    if let Ok(mut resp) = self.http.get(&url).send().await {
                        let mut buf = Vec::new();
                        let mut within_cap = true;
                        while let Ok(Some(chunk)) = resp.chunk().await {
                            if buf.len().saturating_add(chunk.len()) > MAX_EXTERNAL_BODY_BYTES {
                                within_cap = false;
                                break;
                            }
                            buf.extend_from_slice(&chunk);
                        }
                        if within_cap {
                            if let Ok(external) = serde_json::from_slice::<Vec<ClawtreeSession>>(&buf)
                            {
                                for mut ext in external.into_iter().take(MAX_EXTERNAL_SESSIONS) {
                                    // Namespace external entity_id so an external bridge cannot
                                    // impersonate internal MetroDeck entity IDs.
                                    ext.entity_id = ext.entity_id.map(|id| {
                                        let trimmed =
                                            id.strip_prefix("clawtree:").unwrap_or(&id);
                                        format!("clawtree:{trimmed}")
                                    });
                                    if !sessions.iter().any(|s| s.name == ext.name) {
                                        sessions.push(ext);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        sessions
    }

    /// Deliver a message to a session in Clawtree format and append it to the durable event log.
    pub async fn send_message(&self, req: ClawtreeSendRequest) -> ClawtreeSendResponse {
        let from = req.from.unwrap_or_else(|| "metrodeck".into());
        let formatted = format!("[clawtree message from {from}] {}", req.message);

        // Record in durable event log so mobile/dashboard clients see Clawtree messages in sync.
        let _ = self.store.append_event(
            "clawtree.message_sent",
            Some(req.to.clone()),
            None,
            json!({
                "to": req.to,
                "from": from,
                "message": req.message,
                "formatted": formatted,
            }),
        );

        // If external Clawtree bridge is configured, forward the message there as well.
        if let Some(ep) = &self.external_endpoint {
            let valid_ep = match validate_external_endpoint(ep) {
                Ok(v) => v,
                Err(e) => {
                    return ClawtreeSendResponse {
                        delivered: false,
                        target: req.to,
                        note: format!("external clawtree bridge rejected ({e}); queued durably in metrodeck"),
                    };
                }
            };
            if let Err(e) = verify_external_endpoint_dns(&valid_ep).await {
                return ClawtreeSendResponse {
                    delivered: false,
                    target: req.to,
                    note: format!("external clawtree bridge blocked ({e}); queued durably in metrodeck"),
                };
            }
            let url = format!("{valid_ep}/send_message");
            let forward = self
                .http
                .post(&url)
                .json(&json!({ "to": req.to, "message": req.message }))
                .send()
                .await;
            match forward {
                Ok(r) if r.status().is_success() => {
                    return ClawtreeSendResponse {
                        delivered: true,
                        target: req.to,
                        note: "delivered via external clawtree bridge and logged durably".into(),
                    };
                }
                Ok(r) => {
                    return ClawtreeSendResponse {
                        delivered: false,
                        target: req.to,
                        note: format!(
                            "external clawtree bridge returned HTTP {}; logged durably in metrodeck",
                            r.status()
                        ),
                    };
                }
                Err(e) => {
                    return ClawtreeSendResponse {
                        delivered: false,
                        target: req.to,
                        note: format!(
                            "external clawtree bridge unreachable ({e}); queued durably in metrodeck"
                        ),
                    };
                }
            }
        }

        ClawtreeSendResponse {
            delivered: true,
            target: req.to,
            note: "queued for session via metrodeck clawtree view".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_endpoint_validation_blocks_ssrf_query_and_fragment() {
        assert!(validate_external_endpoint("http://127.0.0.1:7900").is_ok());
        assert!(validate_external_endpoint("https://clawtree.lan:7900/api").is_ok());
        assert!(validate_external_endpoint("http://127.0.0.1:7900?x=1").is_err());
        assert!(validate_external_endpoint("http://127.0.0.1:7900#frag").is_err());
        assert!(validate_external_endpoint("http://169.254.169.254/latest").is_err());
        assert!(validate_external_endpoint("http://[64:ff9b::169.254.169.254]").is_err());
        assert!(validate_external_endpoint("http://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]").is_err());
        assert!(validate_external_endpoint("http://[::ffff:0:169.254.169.254]").is_err());
        assert!(validate_external_endpoint("http://[fe80::1]:7900").is_err());
        assert!(validate_external_endpoint("http://metadata.google.internal").is_err());
        assert!(validate_external_endpoint("ftp://127.0.0.1:7900").is_err());
    }
}
