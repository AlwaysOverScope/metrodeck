//! Strict CIDR-validated native HTTP bridge for Android & Desktop Tauri clients.
//!
//! Android's XML `<network-security-config>` cannot express RFC1918 (`192.168.0.0/16`,
//! `10.0.0.0/8`, `172.16.0.0/12`) or Tailscale/NetBird CGNAT (`100.64.0.0/10`, `fc00::/7`)
//! IP ranges when `<base-config cleartextTrafficPermitted="false">` is enforced globally.
//!
//! This module allows the Android app to fan-out probe and talk to local LAN IPs and
//! Tailscale IPs directly while still hard-blocking all public plaintext HTTP, cloud
//! metadata IPs (`169.254.0.0/16`, `fe80::/10`), `0.0.0.0`, and HTTP redirects.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::{Deserialize, Serialize};

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MAX_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, Deserialize)]
pub struct PrivateHttpFetchRequest {
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrivateHttpFetchResponse {
    pub status: u16,
    pub ok: bool,
    pub body: String,
    pub content_type: Option<String>,
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_link_local() // blocks 169.254.169.254 metadata
                || v4 == Ipv4Addr::new(100, 100, 100, 200) // Alibaba Cloud metadata
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (segs[0] & 0xffc0) == 0xfec0 // deprecated site-local fec0::/10
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) // AWS IMDSv2 IPv6
        }
    }
}

fn is_blocked_metadata_hostname(host: &str) -> bool {
    let lower = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    )
}

fn is_private_or_mesh_ip(ip: IpAddr) -> bool {
    if is_disallowed_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || a == 10 // 10.0.0.0/8 RFC1918
                || (a == 172 && (16..=31).contains(&b)) // 172.16.0.0/12 RFC1918
                || (a == 192 && b == 168) // 192.168.0.0/16 RFC1918
                || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 Tailscale/NetBird CGNAT
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_or_mesh_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA (includes fd7a:115c:a1e0::/48)
        }
    }
}

fn is_private_or_mesh_host(host: &str) -> bool {
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean.is_empty() {
        return false;
    }
    if clean == "localhost" {
        return true;
    }
    if clean.ends_with(".ts.net")
        || clean.ends_with(".netbird.cloud")
        || clean.ends_with(".netbird.selfhosted")
        || clean.ends_with(".local")
        || clean.ends_with(".lan")
        || clean.ends_with(".home.arpa")
    {
        return true;
    }
    if let Ok(v4) = clean.parse::<Ipv4Addr>() {
        return is_private_or_mesh_ip(IpAddr::V4(v4));
    }
    if let Ok(v6) = clean.parse::<Ipv6Addr>() {
        return is_private_or_mesh_ip(IpAddr::V6(v6));
    }
    false
}

/// Validates that a URL is permitted by the native private-LAN / mesh HTTP bridge.
/// - `https://`: allowed for any non-metadata host.
/// - `http://`: allowed ONLY for loopback, RFC1918 LAN, Tailscale/NetBird CGNAT/ULA IPs,
///   or explicit mesh/mDNS domains (`.ts.net`, `.netbird.*`, `.local`, `.lan`, `.home.arpa`).
/// - Rejects public plaintext HTTP, `169.254.169.254`, `fe80::`, `0.0.0.0`, and non-HTTP schemes.
pub fn validate_private_http_url(raw: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(raw.trim()).map_err(|e| format!("invalid URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL must not contain embedded credentials".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL missing hostname".to_string())?;
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    if is_blocked_metadata_hostname(clean_host) {
        return Err(format!("disallowed metadata host '{clean_host}'"));
    }
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if is_disallowed_ip(ip) {
            return Err(format!("disallowed target IP '{clean_host}'"));
        }
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            if is_private_or_mesh_host(clean_host) {
                Ok(parsed)
            } else {
                Err(format!(
                    "plaintext http:// is blocked for non-private host '{clean_host}'"
                ))
            }
        }
        other => Err(format!("unsupported URL scheme '{other}'")),
    }
}

pub fn is_loopback_or_mesh_vpn_ip(ip: IpAddr) -> bool {
    if is_disallowed_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback() || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_loopback_or_mesh_vpn_ip(IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            v6.is_loopback()
                || (segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0)
        }
    }
}

/// Returns `true` only when sending an OIDC/device `Authorization: Bearer` token to `url` is safe:
/// - `https://` to any non-metadata, non-disallowed host
/// - `http://` ONLY to loopback (`127.0.0.0/8`, `::1`, `localhost`) or verified mesh VPN
///   (Tailscale/NetBird CGNAT `100.64.0.0/10`, Tailscale IPv6 `fd7a:115c:a1e0::/48`,
///   `.ts.net`, `.netbird.cloud`, `.netbird.selfhosted`).
/// Plaintext HTTP to RFC1918 LAN IPs or arbitrary public hosts returns `false`.
pub fn is_safe_for_bearer_auth(url: &reqwest::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean.is_empty() || is_blocked_metadata_hostname(&clean) {
        return false;
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        if is_disallowed_ip(ip) {
            return false;
        }
    }
    match url.scheme() {
        "https" => true,
        "http" => {
            if clean == "localhost"
                || clean.ends_with(".ts.net")
                || clean.ends_with(".netbird.cloud")
                || clean.ends_with(".netbird.selfhosted")
            {
                return true;
            }
            if let Ok(ip) = clean.parse::<IpAddr>() {
                return is_loopback_or_mesh_vpn_ip(ip);
            }
            false
        }
        _ => false,
    }
}

#[derive(Debug)]
pub struct PrivateHttpSafeDnsResolver {
    pub require_private_or_mesh: bool,
    pub require_loopback_or_mesh_vpn: bool,
}

impl PrivateHttpSafeDnsResolver {
    pub fn new(require_private_or_mesh: bool) -> Self {
        Self {
            require_private_or_mesh,
            require_loopback_or_mesh_vpn: false,
        }
    }

    /// Strict DNS resolver for authenticated plaintext `http://` requests: only permits
    /// loopback (`127.0.0.0/8`, `::1`) and verified mesh VPN IPs (`100.64.0.0/10`,
    /// `fd7a:115c:a1e0::/48`), rejecting RFC1918 LAN IPs and generic ULAs even if DNS
    /// resolves `*.ts.net`, `*.netbird.*`, or `localhost` to a LAN address.
    pub fn new_strict_mesh_or_loopback() -> Self {
        Self {
            require_private_or_mesh: true,
            require_loopback_or_mesh_vpn: true,
        }
    }
}

fn validate_resolved_ip_for_policy(
    host: &str,
    ip: IpAddr,
    require_private_or_mesh: bool,
    require_loopback_or_mesh_vpn: bool,
) -> Result<(), std::io::Error> {
    if is_disallowed_ip(ip) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("target host '{host}' resolved to disallowed IP '{ip}'"),
        ));
    }
    if require_loopback_or_mesh_vpn && !is_loopback_or_mesh_vpn_ip(ip) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "authenticated plaintext http:// host '{host}' resolved to non-loopback/non-mesh-VPN IP '{ip}'"
            ),
        ));
    }
    if require_private_or_mesh && !is_private_or_mesh_ip(ip) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("plaintext http:// host '{host}' resolved to non-private IP '{ip}'"),
        ));
    }
    Ok(())
}

impl Resolve for PrivateHttpSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let require_private = self.require_private_or_mesh;
        let require_mesh_vpn = self.require_loopback_or_mesh_vpn;
        Box::pin(async move {
            if is_blocked_metadata_hostname(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("blocked cloud metadata host '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let clean = host
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_string();
            let addrs: Vec<SocketAddr> = if let Ok(ip) = clean.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                let lookup_host = clean.clone();
                tokio::task::spawn_blocking(move || {
                    (lookup_host.as_str(), 0u16)
                        .to_socket_addrs()
                        .map(|iter| iter.collect::<Vec<_>>())
                })
                .await
                .map_err(|e| {
                    Box::new(std::io::Error::other(format!("DNS task join error: {e}")))
                        as Box<dyn std::error::Error + Send + Sync>
                })?
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
            };
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS resolution returned no addresses for '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                validate_resolved_ip_for_policy(
                    &host,
                    addr.ip(),
                    require_private,
                    require_mesh_vpn,
                )
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

fn build_hardened_client(
    require_private_or_mesh: bool,
    require_loopback_or_mesh_vpn: bool,
) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        // Never follow redirects automatically so a LAN host cannot redirect a Bearer token
        // to a public cleartext endpoint or metadata address.
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PrivateHttpSafeDnsResolver {
            require_private_or_mesh,
            require_loopback_or_mesh_vpn,
        }))
        .pool_max_idle_per_host(8)
        .build()
        .map_err(|e| format!("failed to build hardened HTTP client: {e}"))
}

fn shared_client(
    is_plaintext_http: bool,
    require_loopback_or_mesh_vpn: bool,
) -> Result<&'static reqwest::Client, String> {
    if !is_plaintext_http {
        static HTTPS_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
        HTTPS_CLIENT
            .get_or_init(|| build_hardened_client(false, false))
            .as_ref()
            .map_err(Clone::clone)
    } else if require_loopback_or_mesh_vpn {
        static HTTP_MESH_STRICT_CLIENT: OnceLock<Result<reqwest::Client, String>> =
            OnceLock::new();
        HTTP_MESH_STRICT_CLIENT
            .get_or_init(|| build_hardened_client(true, true))
            .as_ref()
            .map_err(Clone::clone)
    } else {
        static HTTP_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
        HTTP_CLIENT
            .get_or_init(|| build_hardened_client(true, false))
            .as_ref()
            .map_err(Clone::clone)
    }
}

fn is_sensitive_auth_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("proxy-authorization")
}

/// Filters outbound headers for `mobile_private_http_fetch`:
/// - Always drops `Host`.
/// - Strips `Authorization`, `Cookie`, and `Proxy-Authorization` whenever `is_safe_for_bearer_auth(url)`
///   is false (plaintext LAN / non-mesh HTTP).
/// - Returns `(filtered_headers, has_auth_headers)` so callers can enforce the strict
///   loopback/mesh-VPN DNS resolver whenever auth headers ride over `http://`.
fn filter_request_headers<'a>(
    url: &reqwest::Url,
    headers: &'a HashMap<String, String>,
) -> (Vec<(&'a str, &'a str)>, bool) {
    let bearer_safe = is_safe_for_bearer_auth(url);
    let mut out = Vec::with_capacity(headers.len());
    let mut has_auth_headers = false;
    for (k, v) in headers {
        let name = k.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("host") {
            continue;
        }
        if is_sensitive_auth_header(name) {
            if !bearer_safe {
                continue;
            }
            has_auth_headers = true;
        }
        out.push((name, v.as_str()));
    }
    (out, has_auth_headers)
}

#[tauri::command]
pub async fn mobile_private_http_fetch(
    req: PrivateHttpFetchRequest,
) -> Result<PrivateHttpFetchResponse, String> {
    let url = validate_private_http_url(&req.url)?;
    let is_plaintext_http = url.scheme() == "http";
    let method_str = req
        .method
        .as_deref()
        .unwrap_or("GET")
        .trim()
        .to_ascii_uppercase();
    let method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|_| format!("invalid HTTP method '{method_str}'"))?;
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(300, MAX_TIMEOUT_MS);

    let (filtered_headers, has_auth_headers) = filter_request_headers(&url, &req.headers);
    let require_mesh_strict = is_plaintext_http && has_auth_headers;
    let client = shared_client(is_plaintext_http, require_mesh_strict)?;
    let mut builder = client
        .request(method, url)
        .timeout(Duration::from_millis(timeout_ms));

    for (name, val) in filtered_headers {
        builder = builder.header(name, val);
    }

    if let Some(body) = req.body {
        builder = builder.body(body);
    }

    let mut resp = builder
        .send()
        .await
        .map_err(|e| format!("private http fetch failed: {e}"))?;
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    if let Some(cl) = resp.content_length() {
        if cl > MAX_RESPONSE_BYTES as u64 {
            return Err(format!(
                "response exceeded maximum size ({} bytes)",
                MAX_RESPONSE_BYTES
            ));
        }
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading response body: {e}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(format!(
                "response exceeded maximum size ({} bytes)",
                MAX_RESPONSE_BYTES
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();

    Ok(PrivateHttpFetchResponse {
        status,
        ok,
        body,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::validate_private_http_url;

    #[test]
    fn validate_private_http_url_allows_private_lan_mesh_and_https_while_blocking_public_http() {
        for ok in [
            "http://192.168.1.50:8420/health",
            "http://10.0.0.12:8420/api/v1/sync",
            "http://172.16.5.2:8420/health",
            "http://100.86.10.5:8420/health",
            "http://[fd7a:115c:a1e0::1]:8420/health",
            "http://127.0.0.1:8420/health",
            "http://homelab.tail1234.ts.net:8420/health",
            "http://node.netbird.cloud:8420/health",
            "https://deck.example.com/api/v1/overview",
        ] {
            assert!(
                validate_private_http_url(ok).is_ok(),
                "expected allowed URL: {ok}"
            );
        }

        for bad in [
            "http://example.com/api",
            "http://8.8.8.8:8420/health",
            "http://100.128.0.1:8420/health",
            "http://172.32.0.1:8420/health",
            "http://169.254.169.254/latest/meta-data",
            "https://169.254.169.254/latest/meta-data",
            "https://100.100.100.200/latest/meta-data",
            "https://[fd00:ec2::254]/latest/meta-data",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://user:pass@deck.example.com/api",
            "http://[fe80::1]:8420/health",
            "http://0.0.0.0:8420/health",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            assert!(
                validate_private_http_url(bad).is_err(),
                "expected blocked URL: {bad}"
            );
        }
    }

    #[test]
    fn is_safe_for_bearer_auth_blocks_plaintext_lan_and_public_http() {
        use super::is_safe_for_bearer_auth;

        for ok in [
            "https://deck.example.com/api/v1/agents",
            "https://192.168.1.50:8443/api/v1/agents",
            "http://127.0.0.1:8420/api/v1/agents",
            "http://localhost:8420/api/v1/agents",
            "http://[::1]:8420/api/v1/agents",
            "http://100.86.10.5:8420/api/v1/agents",
            "http://[fd7a:115c:a1e0::1]:8420/api/v1/agents",
            "http://homelab.tail1234.ts.net:8420/api/v1/agents",
            "http://node.netbird.cloud:8420/api/v1/agents",
            "http://node.netbird.selfhosted:8420/api/v1/agents",
        ] {
            let u = reqwest::Url::parse(ok).unwrap();
            assert!(is_safe_for_bearer_auth(&u), "expected bearer-safe URL: {ok}");
        }

        for bad in [
            "http://192.168.1.50:8420/api/v1/agents",
            "http://10.0.0.12:8420/api/v1/agents",
            "http://172.16.5.2:8420/api/v1/agents",
            "http://homelab.local:8420/api/v1/agents",
            "http://homelab.lan:8420/api/v1/agents",
            "http://example.com/api/v1/agents",
            "http://100.100.100.200/latest/meta-data",
            "https://169.254.169.254/latest/meta-data",
            "https://metadata.google.internal/computeMetadata/v1/",
        ] {
            let u = reqwest::Url::parse(bad).unwrap();
            assert!(!is_safe_for_bearer_auth(&u), "expected bearer-blocked URL: {bad}");
        }
    }

    #[test]
    fn strict_mesh_dns_policy_rejects_rfc1918_lan_and_generic_ula_ips() {
        use super::validate_resolved_ip_for_policy;
        use std::net::IpAddr;

        for ok_ip in ["127.0.0.1", "::1", "100.64.0.1", "100.86.10.5", "fd7a:115c:a1e0::1"] {
            let ip: IpAddr = ok_ip.parse().unwrap();
            assert!(
                validate_resolved_ip_for_policy("homelab.ts.net", ip, true, true).is_ok(),
                "expected strict mesh policy to allow {ok_ip}"
            );
        }

        for blocked_ip in [
            "192.168.1.50",
            "10.0.0.12",
            "172.16.5.2",
            "fd00::1",
            "fc00::1234",
            "8.8.8.8",
            "169.254.169.254",
            "100.100.100.200",
            "fd00:ec2::254",
        ] {
            let ip: IpAddr = blocked_ip.parse().unwrap();
            assert!(
                validate_resolved_ip_for_policy("homelab.ts.net", ip, true, true).is_err(),
                "expected strict mesh policy to reject {blocked_ip}"
            );
        }
    }

    #[test]
    fn filter_request_headers_strips_auth_on_plaintext_lan_and_flags_bearer_safe_http() {
        use super::filter_request_headers;
        use std::collections::HashMap;

        let mut hdrs = HashMap::new();
        hdrs.insert("Authorization".to_string(), "Bearer secret-oidc".to_string());
        hdrs.insert("Cookie".to_string(), "session=abc".to_string());
        hdrs.insert("Proxy-Authorization".to_string(), "Basic xyz".to_string());
        hdrs.insert("Host".to_string(), "spoof.example".to_string());
        hdrs.insert("Accept".to_string(), "application/json".to_string());

        let lan_url = reqwest::Url::parse("http://192.168.1.50:8420/api/v1/agents").unwrap();
        let (lan_out, lan_has_auth) = filter_request_headers(&lan_url, &hdrs);
        assert!(!lan_has_auth);
        assert_eq!(lan_out, vec![("Accept", "application/json")]);

        let mesh_url = reqwest::Url::parse("http://homelab.tail1234.ts.net:8420/api/v1/agents").unwrap();
        let (mesh_out, mesh_has_auth) = filter_request_headers(&mesh_url, &hdrs);
        assert!(mesh_has_auth);
        assert!(mesh_out.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
        assert!(mesh_out.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")));
        assert!(!mesh_out.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")));
    }
}
