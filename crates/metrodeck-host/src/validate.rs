use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::{HostError, HostResult};

/// Allowed environment variable prefixes for reading host-side provider tokens.
/// Narrow provider prefixes prevent arbitrary host secrets (e.g. `AWS_SECRET_ACCESS_KEY`,
/// `METRODECK_VAULT_PASSPHRASE`, `METRODECK_API_TOKEN`) from ever being read via host config.
#[allow(dead_code)]
pub const ALLOWED_SECRET_ENV_PREFIXES: &[&str] = &[
    "PVE_",
    "PROXMOX_",
    "CLOUD_",
    "DO_",
    "DIGITALOCEAN_",
    "AE_INFRA_",
];

/// Validate an SSH target (`host` or `user@host`).
/// Rejects leading `-` (SSH option injection), whitespace, control chars, and shell metacharacters.
pub fn validate_ssh_target(target: &str) -> HostResult<&str> {
    let t = target.trim();
    if t.is_empty() || t.len() > 255 {
        return Err(HostError::Config("invalid ssh_target: empty or too long".into()));
    }
    if t.starts_with('-') {
        return Err(HostError::Config(
            "invalid ssh_target: must not start with '-'".into(),
        ));
    }
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(HostError::Config(
            "invalid ssh_target: must not contain whitespace or control characters".into(),
        ));
    }

    let (user_opt, host) = match t.split_once('@') {
        Some((u, h)) => {
            if h.contains('@') {
                return Err(HostError::Config(
                    "invalid ssh_target: multiple '@' characters".into(),
                ));
            }
            (Some(u), h)
        }
        None => (None, t),
    };

    if let Some(user) = user_opt {
        if user.is_empty()
            || user.starts_with('-')
            || !user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(HostError::Config(
                "invalid ssh_target: illegal characters in username".into(),
            ));
        }
    }

    if host.is_empty() || host.starts_with('-') {
        return Err(HostError::Config(
            "invalid ssh_target: invalid hostname".into(),
        ));
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
    {
        return Err(HostError::Config(
            "invalid ssh_target: illegal characters in hostname".into(),
        ));
    }

    Ok(t)
}

/// Validate a systemd unit name (`^[A-Za-z0-9@._-]+\.service$`, no leading `-`, no `..`).
pub fn validate_systemd_unit(unit: &str) -> HostResult<&str> {
    if unit.is_empty() || unit.len() > 128 {
        return Err(HostError::Config(
            "invalid systemd_unit: empty or too long".into(),
        ));
    }
    if unit.starts_with('-') || unit.contains("..") {
        return Err(HostError::Config(
            "invalid systemd_unit: must not start with '-' or contain '..'".into(),
        ));
    }
    let Some(stem) = unit.strip_suffix(".service") else {
        return Err(HostError::Config(
            "invalid systemd_unit: must end with '.service'".into(),
        ));
    };
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-'))
    {
        return Err(HostError::Config(
            "invalid systemd_unit: contains disallowed characters".into(),
        ));
    }
    Ok(unit)
}

/// Validate a local host systemd unit name.
/// Enforces `validate_systemd_unit` AND restricts unit names to managed service prefixes
/// (`metrodeck-`, `ae-`, `lockai`) so arbitrary system services (like `sshd.service`) cannot be stopped/started.
pub fn validate_local_systemd_unit(unit: &str) -> HostResult<&str> {
    let valid = validate_systemd_unit(unit)?;
    let allowed = valid.starts_with("metrodeck-")
        || valid.starts_with("ae-")
        || valid == "lockai.service"
        || valid.starts_with("lockai-")
        || valid.starts_with("lockai@");
    if !allowed {
        return Err(HostError::Config(format!(
            "disallowed local systemd_unit '{valid}': must be prefixed with 'metrodeck-', 'ae-', or 'lockai'"
        )));
    }
    Ok(valid)
}

/// Strict container runtime allowlist: only `"docker"` or `"podman"`.
pub fn validate_docker_runtime(runtime: &str) -> HostResult<&'static str> {
    match runtime {
        "docker" => Ok("docker"),
        "podman" => Ok("podman"),
        other => Err(HostError::Config(format!(
            "unsupported container runtime '{other}': must be 'docker' or 'podman'"
        ))),
    }
}

/// Validate Docker/Podman container name (`^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`).
pub fn validate_docker_name(name: &str) -> HostResult<&str> {
    if name.is_empty() || name.len() > 128 {
        return Err(HostError::Config(
            "invalid container_name: empty or too long".into(),
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(HostError::Config(
            "invalid container_name: must start with an ASCII letter or digit".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(HostError::Config(
            "invalid container_name: contains disallowed characters".into(),
        ));
    }
    Ok(name)
}

/// Validate Docker/Podman image reference (no leading `-`, no whitespace/control chars).
pub fn validate_docker_image(image: &str) -> HostResult<&str> {
    if image.is_empty() || image.len() > 256 {
        return Err(HostError::Config(
            "invalid docker image: empty or too long".into(),
        ));
    }
    if image.starts_with('-') {
        return Err(HostError::Config(
            "invalid docker image: must not start with '-'".into(),
        ));
    }
    if image.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(HostError::Config(
            "invalid docker image: must not contain whitespace or control characters".into(),
        ));
    }
    if !image
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-'))
    {
        return Err(HostError::Config(
            "invalid docker image: contains disallowed characters".into(),
        ));
    }
    Ok(image)
}

/// Validate Docker `-p` publish_port spec (no leading `-`, no whitespace/control chars).
pub fn validate_docker_publish_port(port: &str) -> HostResult<&str> {
    if port.is_empty() || port.len() > 128 || port.starts_with('-') {
        return Err(HostError::Config(
            "invalid publish_port: empty, too long, or starts with '-'".into(),
        ));
    }
    if !port
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'/' | b'-' | b'[' | b']'))
    {
        return Err(HostError::Config(
            "invalid publish_port: contains disallowed characters".into(),
        ));
    }
    Ok(port)
}

/// Validate an environment variable name used for reading provider secrets against
/// an explicit list of allowed prefixes.
pub fn validate_secret_env_name_with_prefixes<'a>(
    env_name: &'a str,
    allowed_prefixes: &[&str],
) -> HostResult<&'a str> {
    let trimmed = env_name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(HostError::Config(
            "invalid secret env var name: empty or too long".into(),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(HostError::Config(format!(
            "invalid secret env var name '{trimmed}': must match [A-Z0-9_]+"
        )));
    }
    if !allowed_prefixes
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return Err(HostError::Config(format!(
            "disallowed secret env var '{trimmed}': must start with one of {}",
            allowed_prefixes.join(", ")
        )));
    }
    Ok(trimmed)
}

/// Validate an environment variable name used for reading provider secrets.
/// Only allows explicit infra prefixes (`PVE_`, `PROXMOX_`, `CLOUD_`, `DO_`, `DIGITALOCEAN_`, `AE_INFRA_`).
#[allow(dead_code)]
pub fn validate_secret_env_name(env_name: &str) -> HostResult<&str> {
    validate_secret_env_name_with_prefixes(env_name, ALLOWED_SECRET_ENV_PREFIXES)
}

/// Validate a Proxmox node name (`^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$`, no `..`).
pub fn validate_pve_node(node: &str) -> HostResult<&str> {
    if node.is_empty() || node.len() > 63 || node.contains("..") {
        return Err(HostError::Config(
            "invalid proxmox node: empty, too long, or contains '..'".into(),
        ));
    }
    let bytes = node.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(HostError::Config(format!(
            "invalid proxmox node '{node}': must match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,62}}$"
        )));
    }
    Ok(node)
}

/// Validate a Proxmox `vm_type` (`"qemu"` or `"lxc"`).
pub fn validate_pve_vm_type(vm_type: &str) -> HostResult<&'static str> {
    match vm_type {
        "qemu" => Ok("qemu"),
        "lxc" => Ok("lxc"),
        other => Err(HostError::Config(format!(
            "invalid proxmox vm_type '{other}': must be 'qemu' or 'lxc'"
        ))),
    }
}

/// Validate a Proxmox VMID (positive integer / ASCII digits only).
pub fn validate_pve_vmid(val: &serde_json::Value, field: &str) -> HostResult<u64> {
    let parsed = if let Some(n) = val.as_u64() {
        Some(n)
    } else if let Some(s) = val.as_str() {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse::<u64>().ok()
        } else {
            None
        }
    } else {
        None
    };

    match parsed {
        Some(id) if id > 0 => Ok(id),
        _ => Err(HostError::Config(format!(
            "invalid proxmox {field}: must be a positive digits-only integer"
        ))),
    }
}

/// Validate a URL path segment identifier (e.g. `sandbox_id`, `session_id`, `request_id`).
/// Allows only ASCII alphanumeric, `_`, and `-` (no `/`, `?`, `#`, `..`, whitespace).
pub fn validate_path_id<'a>(field: &str, id: &'a str) -> HostResult<&'a str> {
    if id.is_empty() || id.len() > 128 {
        return Err(HostError::Config(format!(
            "invalid {field}: empty or too long"
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(HostError::Config(format!(
            "invalid {field}: must contain only ASCII alphanumeric, '_' or '-'"
        )));
    }
    Ok(id)
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    // 169.254.0.0/16 (link-local / cloud IMDS)
    if ip.is_link_local() {
        return true;
    }
    // 100.100.100.200 (Alibaba Cloud metadata)
    if ip == Ipv4Addr::new(100, 100, 100, 200) {
        return true;
    }
    // 0.0.0.0/8 (unspecified / current network)
    if octets[0] == 0 {
        return true;
    }
    // 198.18.0.0/15 (RFC 2544 benchmarking / CGNAT-adjacent)
    if octets[0] == 198 && (octets[1] & 0xfe) == 18 {
        return true;
    }
    if ip.is_multicast() || ip.is_broadcast() {
        return true;
    }
    false
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    // fe80::/10 (link-local)
    if (segs[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    // fec0::/10 (deprecated site-local)
    if (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    // fd00:ec2::254 (AWS IPv6 IMDS)
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return true;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    // ::ffff:0:0/96 (IPv4-mapped IPv6)
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    // ::ffff:0:0:0/96 (RFC 2765 SIIT IPv4-translated IPv6)
    if segs[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    // ::/96 (deprecated IPv4-compatible IPv6; allow ::1 loopback)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() {
        return true;
    }
    // 64:ff9b::/96 (RFC 6052 NAT64 well-known) and 64:ff9b:1::/48 (RFC 8215 local-use NAT64)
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
    // 2002::/16 (6to4 tunneling)
    if segs[0] == 0x2002 {
        return true;
    }
    false
}

pub(crate) fn is_blocked_ip(ip: IpAddr) -> bool {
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

fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// Validate a remote infrastructure endpoint URL (Proxmox API, Cloud VM webhooks).
/// Requires `https://`, rejects embedded credentials, query strings, fragments, and blocks
/// cloud metadata / link-local / NAT64 / tunneling IPs.
pub fn validate_https_endpoint(raw: &str) -> HostResult<String> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| HostError::Config(format!("invalid endpoint URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(HostError::Config(format!(
            "endpoint URL must use https:// (got '{}')",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(HostError::Config(
            "endpoint URL must not contain embedded credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(HostError::Config(
            "endpoint URL must not contain a query string or fragment".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| HostError::Config("endpoint URL missing host".into()))?;
    if is_blocked_host_str(host) {
        return Err(HostError::Config(format!(
            "endpoint host '{host}' is blocked (metadata/link-local address)"
        )));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Validate a `lock-ai` daemon endpoint URL.
/// Enforces `https://` for all non-loopback hosts; permits `http://` only for loopback
/// (`localhost`, `127.0.0.0/8`, `::1`). Rejects query strings, fragments, credentials, and
/// metadata/link-local/NAT64 IPs.
pub fn validate_lockai_endpoint(raw: &str) -> HostResult<String> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| HostError::Config(format!("invalid lock-ai endpoint URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(HostError::Config(
            "lock-ai endpoint URL must not contain embedded credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(HostError::Config(
            "lock-ai endpoint URL must not contain a query string or fragment".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| HostError::Config("lock-ai endpoint URL missing host".into()))?;
    if is_blocked_host_str(host) {
        return Err(HostError::Config(format!(
            "lock-ai endpoint host '{host}' is blocked (metadata/link-local address)"
        )));
    }
    match parsed.scheme() {
        "https" => {}
        "http" if is_loopback_host(host) => {}
        "http" => {
            return Err(HostError::Config(format!(
                "non-loopback lock-ai endpoint '{host}' must use https://"
            )));
        }
        other => {
            return Err(HostError::Config(format!(
                "unsupported lock-ai endpoint scheme '{other}'"
            )));
        }
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Perform async DNS resolution on a validated endpoint URL and verify that every resolved
/// `IpAddr` is outside blocked SSRF/metadata/tunneling ranges (and, for `http://` endpoints,
/// resolves exclusively to loopback addresses).
pub async fn verify_endpoint_dns(raw_url: &str) -> HostResult<()> {
    let parsed = reqwest::Url::parse(raw_url.trim())
        .map_err(|e| HostError::Config(format!("invalid endpoint URL: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| HostError::Config("endpoint URL missing host".into()))?;
    let is_http = parsed.scheme() == "http";
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);

    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(HostError::Config(format!(
                "endpoint IP '{ip}' is blocked (metadata/link-local/reserved address)"
            )));
        }
        if is_http && !ip.is_loopback() {
            return Err(HostError::Config(format!(
                "non-loopback HTTP endpoint IP '{ip}' is disallowed"
            )));
        }
        return Ok(());
    }

    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((unbracketed, port))
        .await
        .map_err(|e| HostError::Http(format!("DNS resolution failed for '{host}': {e}")))?
        .collect();

    if addrs.is_empty() {
        return Err(HostError::Http(format!(
            "DNS resolution returned no addresses for '{host}'"
        )));
    }
    for addr in addrs {
        let ip = addr.ip();
        if is_blocked_ip(ip) {
            return Err(HostError::Config(format!(
                "endpoint host '{host}' resolved to blocked address '{ip}'"
            )));
        }
        if is_http && !ip.is_loopback() {
            return Err(HostError::Config(format!(
                "HTTP endpoint host '{host}' resolved to non-loopback address '{ip}'"
            )));
        }
    }
    Ok(())
}

/// DNS-pinning `reqwest::dns::Resolve` implementation that inspects every resolved IP
/// immediately prior to dialing, eliminating DNS rebinding TOCTOU windows.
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

pub(crate) const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Read an HTTP response body with a strict upper bound to prevent memory exhaustion.
pub(crate) async fn read_response_bytes_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> HostResult<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| HostError::Http(format!("reading response chunk: {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(HostError::Http(format!(
                "response body exceeded maximum allowed size of {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(crate) async fn read_response_text_capped(
    resp: reqwest::Response,
    max_bytes: usize,
) -> String {
    match read_response_bytes_capped(resp, max_bytes).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) => format!("<body truncated or unreadable: {e}>"),
    }
}

pub(crate) async fn read_response_json_capped(
    resp: reqwest::Response,
    max_bytes: usize,
) -> serde_json::Value {
    match read_response_bytes_capped(resp, max_bytes).await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        Err(_) => serde_json::Value::Null,
    }
}

/// Validate a Docker/Podman container name managed by MetroDeck:
/// must satisfy `validate_docker_name` AND start with `"lockai-"`.
pub fn validate_lockai_docker_name(name: &str) -> HostResult<&str> {
    let valid = validate_docker_name(name)?;
    if !valid.starts_with("lockai-") {
        return Err(HostError::Config(format!(
            "disallowed container_name '{valid}': must start with 'lockai-'"
        )));
    }
    Ok(valid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ssh_target_validation_blocks_injection() {
        assert!(validate_ssh_target("operator@10.20.0.50").is_ok());
        assert!(validate_ssh_target("homelab.local").is_ok());
        assert!(validate_ssh_target("-oProxyCommand=id").is_err());
        assert!(validate_ssh_target("user@-evil").is_err());
        assert!(validate_ssh_target("user@host;id").is_err());
        assert!(validate_ssh_target("user@host id").is_err());
        assert!(validate_ssh_target("user@host$(whoami)").is_err());
    }

    #[test]
    fn systemd_unit_validation_enforces_charset_and_local_allowlist() {
        assert!(validate_systemd_unit("lockai.service").is_ok());
        assert!(validate_systemd_unit("metrodeck-worker@1.service").is_ok());
        assert!(validate_systemd_unit("lockai.service; rm -rf /").is_err());
        assert!(validate_systemd_unit("-f.service").is_err());
        assert!(validate_systemd_unit("../sshd.service").is_err());
        assert!(validate_systemd_unit("lockai.timer").is_err());

        // Local allowlist blocks arbitrary system services
        assert!(validate_local_systemd_unit("lockai.service").is_ok());
        assert!(validate_local_systemd_unit("metrodeck-daemon.service").is_ok());
        assert!(validate_local_systemd_unit("ae-daemon.service").is_ok());
        assert!(validate_local_systemd_unit("sshd.service").is_err());
        assert!(validate_local_systemd_unit("systemd-journald.service").is_err());
    }

    #[test]
    fn docker_validation_blocks_flag_and_runtime_injection() {
        assert_eq!(validate_docker_runtime("docker").unwrap(), "docker");
        assert_eq!(validate_docker_runtime("podman").unwrap(), "podman");
        assert!(validate_docker_runtime("/bin/sh").is_err());
        assert!(validate_docker_runtime("bash").is_err());

        assert!(validate_docker_name("lockai-node1").is_ok());
        assert!(validate_docker_name("--privileged").is_err());
        assert!(validate_docker_name("bad name").is_err());

        assert!(validate_docker_image("ghcr.io/lock-ai/lock-ai:latest").is_ok());
        assert!(validate_docker_image("--entrypoint=/bin/sh").is_err());
        assert!(validate_docker_image("img\nevil").is_err());
    }

    #[test]
    fn secret_env_allowlist_blocks_arbitrary_env_vars() {
        assert!(validate_secret_env_name("PVE_API_SECRET").is_ok());
        assert!(validate_secret_env_name("PROXMOX_TOKEN").is_ok());
        assert!(validate_secret_env_name("CLOUD_WEBHOOK_TOKEN").is_ok());
        assert!(validate_secret_env_name("DO_API_TOKEN").is_ok());
        assert!(validate_secret_env_name("DIGITALOCEAN_TOKEN").is_ok());
        assert!(validate_secret_env_name("AE_INFRA_TOKEN").is_ok());

        // CRT-R2-C1: METRODECK_ master secrets must NEVER be readable via host provider config
        assert!(validate_secret_env_name("METRODECK_VAULT_PASSPHRASE").is_err());
        assert!(validate_secret_env_name("METRODECK_API_TOKEN").is_err());
        assert!(validate_secret_env_name("METRODECK_HOST_TOKEN").is_err());
        assert!(validate_secret_env_name("AWS_SECRET_ACCESS_KEY").is_err());
        assert!(validate_secret_env_name("HOME").is_err());
        assert!(validate_secret_env_name("OPENAI_API_KEY").is_err());
        assert!(validate_secret_env_name("PVE_bad-name").is_err());
    }

    #[test]
    fn endpoint_validation_blocks_http_query_fragment_and_metadata_ssrf() {
        assert!(validate_https_endpoint("https://proxmox.lan:8006/api2/json").is_ok());
        assert!(validate_https_endpoint("http://proxmox.lan:8006/api2/json").is_err());
        assert!(validate_https_endpoint("https://proxmox.lan:8006/api2?x=1").is_err());
        assert!(validate_https_endpoint("https://proxmox.lan:8006/api2#frag").is_err());
        assert!(validate_https_endpoint("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_https_endpoint("https://[fe80::1]/api").is_err());
        assert!(validate_https_endpoint("https://[fec0::1]/api").is_err());
        assert!(validate_https_endpoint("https://[fd00:ec2::254]/latest").is_err());
        assert!(validate_https_endpoint("https://[64:ff9b::169.254.169.254]/latest").is_err());
        assert!(validate_https_endpoint("https://[::169.254.169.254]/latest").is_err());
        assert!(validate_https_endpoint("https://[2002:a9fe:a9fe::1]/latest").is_err());
        assert!(validate_https_endpoint("https://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/latest").is_err());
        assert!(validate_https_endpoint("https://[::ffff:0:169.254.169.254]/latest").is_err());
        assert!(validate_https_endpoint("https://198.18.0.1/api").is_err());
        assert!(validate_https_endpoint("https://100.100.100.200/latest").is_err());
        assert!(validate_https_endpoint("https://metadata.google.internal/computeMetadata").is_err());

        assert!(validate_lockai_endpoint("http://127.0.0.1:7700").is_ok());
        assert!(validate_lockai_endpoint("http://localhost:7700").is_ok());
        assert!(validate_lockai_endpoint("http://[::1]:7700").is_ok());
        assert!(validate_lockai_endpoint("http://127.0.0.1:7700?foo=bar").is_err());
        assert!(validate_lockai_endpoint("http://127.0.0.1:7700#frag").is_err());
        assert!(validate_lockai_endpoint("https://10.20.0.50:7700").is_ok());
        assert!(validate_lockai_endpoint("http://10.20.0.50:7700").is_err());
        assert!(validate_lockai_endpoint("https://169.254.169.254").is_err());
    }

    #[tokio::test]
    async fn verify_endpoint_dns_allows_loopback_and_blocks_reserved() {
        assert!(verify_endpoint_dns("http://127.0.0.1:7700").await.is_ok());
        assert!(verify_endpoint_dns("http://[::1]:7700").await.is_ok());
        assert!(verify_endpoint_dns("https://[64:ff9b::169.254.169.254]").await.is_err());
        assert!(verify_endpoint_dns("https://198.18.0.1").await.is_err());
        assert!(verify_endpoint_dns("http://10.20.0.50:7700").await.is_err());
    }

    #[test]
    fn proxmox_and_lockai_path_segments_reject_traversal() {
        assert!(validate_pve_node("pve-01.lan").is_ok());
        assert!(validate_pve_node("../access/users").is_err());
        assert!(validate_pve_node("-bad").is_err());

        assert_eq!(validate_pve_vm_type("qemu").unwrap(), "qemu");
        assert_eq!(validate_pve_vm_type("lxc").unwrap(), "lxc");
        assert!(validate_pve_vm_type("qemu/../../access").is_err());

        assert_eq!(validate_pve_vmid(&json!(201), "vmid").unwrap(), 201);
        assert_eq!(validate_pve_vmid(&json!("201"), "vmid").unwrap(), 201);
        assert!(validate_pve_vmid(&json!("201/../status"), "vmid").is_err());
        assert!(validate_pve_vmid(&json!(0), "vmid").is_err());

        assert!(validate_path_id("sandbox_id", "sbx_01-abc").is_ok());
        assert!(validate_path_id("sandbox_id", "../admin").is_err());
        assert!(validate_path_id("session_id", "s1?foo=bar").is_err());
        assert!(validate_path_id("session_id", "s1#frag").is_err());
    }
}
