//! Shared network SSRF defense, DNS-rebinding-safe `reqwest::dns::Resolve`,
//! bounded HTTP response reading, endpoint origin comparison, URL path-segment
//! validation, and atomic `0600` secret file persistence.

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;

/// Returns `true` if an IPv4 address is cloud metadata, link-local, unspecified,
/// broadcast, multicast, or reserved special-use (blocked for ALL outbound URLs).
pub fn is_metadata_or_special_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_alibaba_meta = o == [100, 100, 100, 200];
    let is_this_network = o[0] == 0;
    let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    let is_reserved = o[0] >= 240;
    v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || is_alibaba_meta
        || is_this_network
        || is_benchmark
        || is_reserved
}

/// Returns `true` if an IPv4 address is private (RFC1918), loopback, or CGNAT (`100.64.0.0/10`).
pub fn is_private_or_loopback_v4(v4: Ipv4Addr) -> bool {
    let is_cgnat = crate::net_routes::in_cgnat(v4);
    v4.is_private() || v4.is_loopback() || is_cgnat || is_metadata_or_special_v4(v4)
}

/// Extract an embedded IPv4 address from RFC 2765 SIIT (`::ffff:0:0:0/96`),
/// NAT64 well-known (`64:ff9b::/96`), NAT64 local-use (`64:ff9b:1::/48`),
/// Teredo (`2001:0000::/32`), 6to4 (`2002::/16`), IPv4-mapped (`::ffff:0:0/96`),
/// or deprecated IPv4-compatible (`::/96`) IPv6 addresses.
fn is_special_transition_v6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    // Deprecated IPv6 site-local (`fec0::/10`)
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
    // AWS EC2 IPv6 IMDS (`fd00:ec2::254`)
    let is_aws_imds_v6 = segs == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254];
    // NAT64 well-known (`64:ff9b::/96`) & local-use (`64:ff9b:1::/48`)
    let is_nat64 = segs[0] == 0x0064
        && segs[1] == 0xff9b
        && ((segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0)
            || segs[2] == 0x0001);
    // Teredo (`2001:0000::/32`)
    let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;
    // 6to4 (`2002::/16`)
    let is_6to4 = segs[0] == 0x2002;
    // RFC 2765 / SIIT IPv4-translated (`::ffff:0:0:0/96`)
    let is_rfc2765_siit = segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0;
    // Deprecated IPv4-compatible IPv6 (`::/96`, excluding `::1` loopback and `::` unspecified)
    let is_v4_compat =
        segs[0..6] == [0, 0, 0, 0, 0, 0] && !v6.is_loopback() && !v6.is_unspecified();
    let is_mapped_blocked = v6
        .to_ipv4_mapped()
        .is_some_and(is_metadata_or_special_v4);

    is_link_local
        || is_site_local
        || v6.is_unspecified()
        || v6.is_multicast()
        || is_aws_imds_v6
        || is_nat64
        || is_teredo
        || is_6to4
        || is_rfc2765_siit
        || is_v4_compat
        || is_mapped_blocked
}

/// Returns `true` if an IP is cloud metadata, link-local, transition-tunnel, or special-use.
/// Blocked for ALL outbound connections (including LAN/homelab infras and peers).
pub fn is_metadata_or_special_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_metadata_or_special_v4(v4),
        IpAddr::V6(v6) => is_special_transition_v6(v6),
    }
}

/// Returns `true` if an IP is loopback, private RFC1918/CGNAT, IPv6 ULA, or metadata/special.
/// Blocked for all remote/internet-facing URL fetches.
pub fn is_private_or_loopback_ip(ip: IpAddr) -> bool {
    if is_metadata_or_special_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => is_private_or_loopback_v4(v4),
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            v6.is_loopback()
                || is_ula
                || v6.to_ipv4_mapped().is_some_and(is_private_or_loopback_v4)
        }
    }
}

pub fn is_blocked_metadata_hostname(bare_lower: &str) -> bool {
    bare_lower == "metadata.google.internal"
        || bare_lower == "metadata.goog"
        || bare_lower == "metadata.azure.internal"
        || bare_lower == "instance-data"
}

pub fn is_private_or_local_hostname(bare_lower: &str) -> bool {
    is_blocked_metadata_hostname(bare_lower)
        || bare_lower == "localhost"
        || bare_lower.ends_with(".localhost")
        || bare_lower.ends_with(".local")
        || bare_lower.ends_with(".internal")
}

/// Custom `reqwest::dns::Resolve` implementation that validates every resolved IP
/// immediately at connect time, defeating DNS rebinding & CNAME-to-metadata SSRF.
#[derive(Debug, Clone)]
pub struct SsrfBlockingResolver {
    /// When `false`: block loopback, RFC1918, CGNAT, ULA, AND all metadata/special IPs.
    /// When `true`: allow loopback/LAN/Tailscale private IPs (for managed infras, peers,
    /// local Ollama, Vault, 1Password Connect) while STILL blocking cloud metadata,
    /// link-local (`169.254.0.0/16`, `fe80::/10`), Alibaba `100.100.100.200`, AWS IMDS
    /// `fd00:ec2::254`, NAT64, Teredo, 6to4, RFC2765, and IPv4-mapped metadata.
    allow_private_and_loopback: bool,
}

impl SsrfBlockingResolver {
    pub fn remote() -> Self {
        Self {
            allow_private_and_loopback: false,
        }
    }

    pub fn allow_lan() -> Self {
        Self {
            allow_private_and_loopback: true,
        }
    }

    pub fn check_ip(&self, ip: IpAddr) -> Result<(), String> {
        if is_metadata_or_special_ip(ip) {
            return Err(format!(
                "SSRF guard blocked resolved metadata/special IP '{ip}'"
            ));
        }
        if !self.allow_private_and_loopback && is_private_or_loopback_ip(ip) {
            return Err(format!(
                "SSRF guard blocked resolved private/loopback IP '{ip}'"
            ));
        }
        Ok(())
    }
}

impl Resolve for SsrfBlockingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let allow_private = self.allow_private_and_loopback;
        let resolver = self.clone();
        Box::pin(async move {
            let bare = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if is_blocked_metadata_hostname(&bare) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("SSRF guard blocked metadata hostname '{bare}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            if !allow_private && is_private_or_local_hostname(&bare) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("SSRF guard blocked private/local hostname '{bare}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }

            if let Ok(ip) = bare.parse::<IpAddr>() {
                resolver.check_ip(ip).map_err(|msg| {
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        msg,
                    )) as Box<dyn std::error::Error + Send + Sync>
                })?;
                let addrs: Addrs = Box::new(std::iter::once(SocketAddr::new(ip, 0)));
                return Ok(addrs);
            }

            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if resolved.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS resolution returned no addresses for '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &resolved {
                resolver.check_ip(addr.ip()).map_err(|msg| {
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        msg,
                    )) as Box<dyn std::error::Error + Send + Sync>
                })?;
            }
            let addrs: Addrs = Box::new(resolved.into_iter());
            Ok(addrs)
        })
    }
}

/// Build a hardened `reqwest::Client` for internet/remote URLs:
/// blocks redirects (`Policy::none()`) and blocks private/loopback/metadata/transition IPs at DNS resolution.
pub fn build_remote_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(Policy::none())
        .dns_resolver(Arc::new(SsrfBlockingResolver::remote()))
        .build()
        .map_err(|e| format!("http client build failed: {e}"))
}

/// Build a hardened `reqwest::Client` for LAN/homelab-permitted endpoints (infras, peers,
/// self-hosted Vault/1Password/GitLab/Ollama): blocks redirects (`Policy::none()`) and blocks
/// cloud metadata, link-local, NAT64, Teredo, 6to4, RFC2765, and IPv4-mapped metadata at DNS resolution.
pub fn build_lan_http_client(
    timeout: Duration,
    tls_skip_verify: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(2))
        .no_proxy()
        .redirect(Policy::none())
        .dns_resolver(Arc::new(SsrfBlockingResolver::allow_lan()));
    if tls_skip_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder
        .build()
        .map_err(|e| format!("http client build failed: {e}"))
}

/// Read an HTTP response body into memory with a strict upper bound (`max_bytes`),
/// guarding against oversized responses even when `Content-Length` is absent or spoofed.
pub async fn read_bounded_response_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len as usize > max_bytes {
            return Err(format!(
                "response body too large ({len} bytes exceeds limit of {max_bytes} bytes)"
            ));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed to read response body: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "response body exceeded maximum size of {max_bytes} bytes"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Return a normalized `(scheme, host_lower, effective_port)` origin string for comparing
/// whether a configured service endpoint changed origin (scheme, host, or port).
pub fn normalize_endpoint_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default().unwrap_or(0);
    Some(format!("{scheme}://{host}:{port}"))
}

/// Returns `true` when `old_url` and `new_url` refer to different origins (or when an
/// existing URL changes to a new/unparseable value).
pub fn endpoint_origin_changed(old_url: Option<&str>, new_url: Option<&str>) -> bool {
    let old_clean = old_url.map(str::trim).filter(|s| !s.is_empty());
    let new_clean = new_url.map(str::trim).filter(|s| !s.is_empty());
    match (old_clean, new_clean) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(o), Some(n)) => {
            if o.eq_ignore_ascii_case(n) {
                return false;
            }
            match (normalize_endpoint_origin(o), normalize_endpoint_origin(n)) {
                (Some(oo), Some(no)) => oo != no,
                _ => o != n,
            }
        }
    }
}

/// Validate a single `conversation_id` path segment (UUID or safe slug) before joining
/// against transcript, brain, or subagent directories. Rejects empty strings, `.` / `..`,
/// path separators, NUL/control chars, whitespace, and excessive length.
pub(crate) fn validate_conversation_id(raw: &str) -> Result<&str, String> {
    if raw.is_empty() || raw.len() > 160 || raw != raw.trim() {
        return Err("conversation_id must be 1..=160 non-whitespace characters".into());
    }
    if raw == "." || raw == ".." || raw.starts_with('.') || raw.contains("..") {
        return Err("conversation_id cannot start with '.' or contain '..'".into());
    }
    if !raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("conversation_id contains disallowed path or control characters".into());
    }
    Ok(raw)
}

/// Percent-encode a URL query parameter value (RFC 3986 unreserved characters preserved).
pub(crate) fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Collect daemon control-plane secret env var names, vault tokens, forge tokens, and unrelated
/// AI provider keys that must be scrubbed from spawned agent subprocesses (RUN-R7-M1).
pub(crate) fn collect_agent_scrub_env_keys(
    ambient_keys: &[String],
    runtime: &metrodeck_protocol::AgentRuntime,
    preserve_host_env: bool,
) -> Vec<String> {
    use metrodeck_protocol::AgentRuntime;

    let mut keys: Vec<String> = vec![
        "AE_PAIRING_TOKEN".into(),
        "METRODECK_PAIRING_TOKEN".into(),
        "MDT_PAIRING_TOKEN".into(),
        "MDT_HUB_REFRESH_TOKEN".into(),
        "AE_LOOPBACK_TOKEN".into(),
        "METRODECK_LOOPBACK_TOKEN".into(),
        "AE_OIDC_CLIENT_SECRET".into(),
        "AE_GOOGLE_CLIENT_SECRET".into(),
        "AE_GITHUB_CLIENT_SECRET".into(),
        "AE_GITLAB_CLIENT_SECRET".into(),
        // Vault & secrets-provider credentials should never leak into agent subprocesses
        "OP_SERVICE_ACCOUNT_TOKEN".into(),
        "BWS_ACCESS_TOKEN".into(),
        "BW_SESSION".into(),
        "VAULT_TOKEN".into(),
        "INFISICAL_TOKEN".into(),
        // Forge tokens are injected explicitly via resolved git credentials when authorized
        "GH_TOKEN".into(),
        "GITHUB_TOKEN".into(),
        "GITLAB_TOKEN".into(),
        "GITLAB_ACCESS_TOKEN".into(),
    ];

    // Dynamically scrub any daemon-scoped *_CLIENT_SECRET / *_SECRET / *_REFRESH_TOKEN / *_PAIRING_TOKEN
    for k in ambient_keys {
        let upper = k.to_ascii_uppercase();
        let is_daemon_prefix = upper.starts_with("AE_")
            || upper.starts_with("METRODECK_")
            || upper.starts_with("MDT_");
        let is_sensitive_suffix = upper.ends_with("_CLIENT_SECRET")
            || upper.ends_with("_PAIRING_TOKEN")
            || upper.ends_with("_REFRESH_TOKEN")
            || (is_daemon_prefix && upper.ends_with("_SECRET"));
        if is_daemon_prefix && is_sensitive_suffix && !keys.iter().any(|e| e == k) {
            keys.push(k.clone());
        }
    }

    // Scrub unrelated AI provider keys (or all AI provider keys when not using host-native auth)
    if !preserve_host_env {
        for k in [
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "OPENAI_API_KEY",
        ] {
            keys.push(k.into());
        }
    } else {
        let unrelated: &[&str] = match runtime {
            AgentRuntime::Claude => &["GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENAI_API_KEY"],
            AgentRuntime::Agy => &["ANTHROPIC_API_KEY", "OPENAI_API_KEY"],
            AgentRuntime::Codex => &["ANTHROPIC_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"],
            AgentRuntime::Custom(_) => &[
                "ANTHROPIC_API_KEY",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "OPENAI_API_KEY",
            ],
        };
        for k in unrelated {
            keys.push((*k).into());
        }
    }

    keys
}

/// Scrub daemon control-plane secrets, vault credentials, forge tokens, and unrelated provider
/// API keys from a spawned agent `tokio::process::Command` BEFORE applying its isolated env map.
pub(crate) fn scrub_agent_child_env(
    cmd: &mut tokio::process::Command,
    runtime: &metrodeck_protocol::AgentRuntime,
    preserve_host_env: bool,
) {
    let ambient: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    for key in collect_agent_scrub_env_keys(&ambient, runtime, preserve_host_env) {
        cmd.env_remove(key);
    }
}

pub(crate) const PEER_WS_MAX_MESSAGE_BYTES: usize = 1024 * 1024;
pub(crate) const PEER_WS_MAX_FRAME_BYTES: usize = 1024 * 1024;
pub(crate) const PEER_WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const PEER_WS_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const PEER_WS_AUTH_CHECK_INTERVAL: Duration = Duration::from_secs(20);
pub(crate) const PEER_WS_PING_INTERVAL: Duration = Duration::from_secs(20);
pub(crate) const PEER_WS_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Validate an outbound peer WebSocket HTTP(S) URL, enforce OIDC transport policy (fail closed),
/// and resolve pinned `SocketAddr`s ONCE so connecting never performs a second DNS lookup
/// (defeating DNS-rebinding SSRF / OIDC token theft: PR242-R7-C1 & TRM-R8-C1).
pub(crate) async fn resolve_pinned_peer_ws_addrs(
    http_url: &str,
    peer_auth_mode: metrodeck_protocol::InfraAuthMode,
    configured_auth_mode: metrodeck_protocol::InfraAuthMode,
    peer_name: &str,
) -> Result<(reqwest::Url, Vec<SocketAddr>, bool), String> {
    use metrodeck_protocol::InfraAuthMode;

    let parsed = crate::extensions::validate_outbound_http_url(http_url, &[])
        .map_err(|e| format!("blocked peer WebSocket URL for '{peer_name}': {e}"))?;
    let is_tls = parsed.scheme() == "https";
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("peer WebSocket URL for '{peer_name}' is missing a host"))?;
    let bare_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if is_tls { 443 } else { 80 });
    let ssrf_checker = SsrfBlockingResolver::allow_lan();

    let resolve_once = || async {
        if let Ok(ip) = bare_host.parse::<IpAddr>() {
            ssrf_checker.check_ip(ip)?;
            return Ok::<Vec<SocketAddr>, String>(vec![SocketAddr::new(ip, port)]);
        }
        let resolved: Vec<SocketAddr> = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((bare_host.as_str(), port)),
        )
        .await
        .map_err(|_| format!("DNS lookup timed out for peer '{peer_name}'"))?
        .map_err(|e| format!("DNS lookup failed for peer '{peer_name}': {e}"))?
        .collect();
        if resolved.is_empty() {
            return Err(format!("DNS lookup returned no addresses for peer '{peer_name}'"));
        }
        for addr in &resolved {
            ssrf_checker.check_ip(addr.ip())?;
        }
        Ok(resolved)
    };

    if peer_auth_mode == InfraAuthMode::Oidc {
        if configured_auth_mode != InfraAuthMode::Oidc {
            return Err(format!(
                "refusing OIDC peer WebSocket to '{peer_name}' without explicit OIDC configuration"
            ));
        }
        let Some(transport) =
            crate::peer_federation::resolve_secure_oidc_peer_transport(http_url).await
        else {
            return Err(format!(
                "refusing OIDC peer WebSocket to '{peer_name}' over insecure or unverified transport"
            ));
        };
        match transport {
            crate::peer_federation::ValidatedOidcTransport::PinnedMesh { addrs, .. } => {
                if addrs.is_empty() {
                    return Err(format!(
                        "pinned mesh transport for peer '{peer_name}' resolved zero addresses"
                    ));
                }
                let mut pinned = Vec::with_capacity(addrs.len());
                for a in addrs {
                    ssrf_checker.check_ip(a.ip())?;
                    pinned.push(SocketAddr::new(a.ip(), port));
                }
                Ok((parsed, pinned, is_tls))
            }
            crate::peer_federation::ValidatedOidcTransport::HttpsOrLoopback => {
                let addrs = resolve_once().await?;
                if !is_tls && addrs.iter().any(|a| !a.ip().is_loopback()) {
                    return Err(format!(
                        "refusing plaintext OIDC peer WebSocket to '{peer_name}' on non-loopback IP"
                    ));
                }
                Ok((parsed, addrs, is_tls))
            }
        }
    } else {
        let addrs = resolve_once().await?;
        Ok((parsed, addrs, is_tls))
    }
}

/// Build a `ws://` or `wss://` URL string from a validated `http://` or `https://` `reqwest::Url`.
fn http_url_to_ws_string(parsed: &reqwest::Url) -> Result<String, String> {
    let mut ws = parsed.clone();
    let ws_scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(format!("unsupported peer WebSocket scheme '{other}'")),
    };
    ws.set_scheme(ws_scheme)
        .map_err(|_| format!("failed converting peer URL scheme to {ws_scheme}"))?;
    Ok(ws.into())
}

/// Shared hardened peer WebSocket connector used by BOTH `vm_terminal.rs` and `tmux.rs`:
/// - Validates outbound URL via `validate_outbound_http_url` and `SsrfBlockingResolver::allow_lan`
/// - Resolves `ValidatedOidcTransport` ONCE and fails closed on insecure OIDC transport or missing token
/// - Dials the pinned `SocketAddr` directly via `tokio::net::TcpStream` under a 10s timeout
/// - Upgrades via `tokio_tungstenite::client_async_tls_with_config` with bounded `WebSocketConfig`
pub(crate) async fn connect_hardened_peer_ws(
    state: &crate::state::AppState,
    peer: &crate::peer_federation::PeerDaemon,
    ws_path_and_query: &str,
    max_message_bytes: usize,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    String,
> {
    use metrodeck_protocol::InfraAuthMode;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::header::{HeaderValue, AUTHORIZATION};
    use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

    let base = peer.base_url.trim().trim_end_matches('/');
    let http_url = format!("{base}{ws_path_and_query}");

    let (parsed, pinned_addrs, is_tls) = resolve_pinned_peer_ws_addrs(
        &http_url,
        peer.auth_mode,
        peer.configured_auth_mode,
        &peer.infra_name,
    )
    .await?;
    let ws_url = http_url_to_ws_string(&parsed)?;

    let mut token = crate::peer_federation::resolve_peer_auth_token(state, peer, false).await;
    if peer.auth_mode != InfraAuthMode::Disabled && token.is_none() {
        return Err(format!(
            "refusing unauthenticated peer WebSocket to '{}' (missing required {:?} credential)",
            peer.infra_name, peer.auth_mode
        ));
    }

    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(max_message_bytes);
    ws_config.max_frame_size = Some(max_message_bytes);

    for attempt in 0..2 {
        let mut req = ws_url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("invalid peer WebSocket URL: {e}"))?;
        if let Some(ref tok) = token {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .map_err(|e| format!("invalid peer auth header: {e}"))?;
            req.headers_mut().insert(AUTHORIZATION, val);
        }

        let dial_and_upgrade = async {
            let mut last_tcp_err: Option<String> = None;
            let mut connected_tcp = None;
            for addr in &pinned_addrs {
                match tokio::net::TcpStream::connect(*addr).await {
                    Ok(stream) => {
                        let _ = stream.set_nodelay(true);
                        connected_tcp = Some(stream);
                        break;
                    }
                    Err(e) => {
                        last_tcp_err = Some(e.to_string());
                    }
                }
            }
            let tcp = connected_tcp.ok_or_else(|| {
                tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    last_tcp_err.unwrap_or_else(|| "no pinned peer address reachable".into()),
                ))
            })?;
            let connector = if is_tls {
                None
            } else {
                Some(tokio_tungstenite::Connector::Plain)
            };
            tokio_tungstenite::client_async_tls_with_config(req, tcp, Some(ws_config), connector)
                .await
        };

        match tokio::time::timeout(PEER_WS_CONNECT_TIMEOUT, dial_and_upgrade).await {
            Ok(Ok((stream, _))) => return Ok(stream),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
                if resp.status().as_u16() == 401
                    && attempt == 0
                    && peer.auth_mode == InfraAuthMode::Oidc =>
            {
                let fresh =
                    crate::peer_federation::resolve_peer_auth_token(state, peer, true).await;
                if fresh.is_some() && fresh != token {
                    token = fresh;
                    continue;
                }
                return Err(format!(
                    "peer '{}' rejected WebSocket auth (401 Unauthorized)",
                    peer.infra_name
                ));
            }
            Ok(Err(e)) => {
                return Err(format!(
                    "failed to connect to peer '{}' WebSocket stream: {e}",
                    peer.infra_name
                ));
            }
            Err(_) => {
                return Err(format!(
                    "peer '{}' did not answer WebSocket connect within {}s",
                    peer.infra_name,
                    PEER_WS_CONNECT_TIMEOUT.as_secs()
                ));
            }
        }
    }
    Err(format!(
        "failed to authenticate WebSocket stream on peer '{}'",
        peer.infra_name
    ))
}

/// Validate a single URL path segment (e.g. GitHub owner, repo name, namespace, mount name).
/// Rejects path traversal, slashes, query/fragment injection, percent-encoding, and control chars.
pub fn validate_url_path_segment<'a>(label: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(format!("{label} must be between 1 and 128 characters"));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(format!("{label} cannot contain '..' path traversal segments"));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '?' | '#' | '%' | '\0' | '\r' | '\n') || c.is_control())
    {
        return Err(format!(
            "{label} contains forbidden URL path/control characters"
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "{label} may only contain ASCII letters, digits, '.', '-', and '_'"
        ));
    }
    Ok(trimmed)
}

/// Validate a slash-separated relative URL path (e.g. GitLab nested group `org/sub`, Vault KV mount
/// or path prefix `secret/metrodeck`). Rejects empty segments, `.` / `..`, `?`, `#`, `%`, `\`, and control chars.
pub fn validate_url_subpath<'a>(label: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(format!("{label} must be between 1 and 256 characters"));
    }
    for seg in trimmed.split('/') {
        validate_url_path_segment(label, seg)?;
    }
    Ok(trimmed)
}

/// Atomically write sensitive secret/credential bytes to `path` with mode `0600` BEFORE
/// writing any payload bytes (prevents TOCTOU world-readable window and symlink clobber).
pub fn write_secret_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write secret file through symlink: {}",
                path.display()
            ));
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid secret file path: {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("secret");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp.{}",
        uuid::Uuid::new_v4().simple()
    ));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("failed to create temp secret file {}: {e}", tmp_path.display()))?;

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to write temp secret file: {e}"));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to atomically replace secret file {}: {e}",
            path.display()
        ));
    }
    Ok(())
}

/// Strictly validate a ZIP archive's Central Directory in pure Rust BEFORE extraction:
/// rejects path traversal (`..`), absolute paths, drive prefixes, symlinks/special files,
/// and zip bombs exceeding `max_total_bytes`.
pub fn validate_zip_archive_bytes(bytes: &[u8], max_total_bytes: u64) -> Result<(), String> {
    if bytes.len() < 22 {
        return Err("zip archive is truncated (< 22 bytes)".into());
    }
    // Locate End of Central Directory (EOCD) record `PK\x05\x06`
    let search_start = bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (search_start..=bytes.len() - 22).rev() {
        if bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([bytes[i + 20], bytes[i + 21]]) as usize;
            if i + 22 + comment_len == bytes.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "invalid zip archive: missing EOCD record".to_string())?;
    let entry_count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        bytes[eocd + 12],
        bytes[eocd + 13],
        bytes[eocd + 14],
        bytes[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;
    if cd_offset == 0xffff_ffff || cd_size == 0xffff_ffff || entry_count == 0xffff {
        return Err("unsupported ZIP64 archive".into());
    }
    if cd_offset.saturating_add(cd_size) > bytes.len() {
        return Err("zip central directory extends past end of archive".into());
    }

    let mut pos = cd_offset;
    let cd_end = cd_offset + cd_size;
    let mut total_uncomp: u64 = 0;
    let mut seen = 0usize;
    while pos < cd_end && seen < entry_count {
        if pos + 46 > cd_end {
            return Err("truncated zip central directory header".into());
        }
        if bytes[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err("invalid zip central directory header signature".into());
        }
        let uncomp_size = u32::from_le_bytes([
            bytes[pos + 24],
            bytes[pos + 25],
            bytes[pos + 26],
            bytes[pos + 27],
        ]);
        if uncomp_size == 0xffff_ffff {
            return Err("unsupported ZIP64 entry size".into());
        }
        let name_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[pos + 30], bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[pos + 32], bytes[pos + 33]]) as usize;
        let ext_attr = u32::from_le_bytes([
            bytes[pos + 38],
            bytes[pos + 39],
            bytes[pos + 40],
            bytes[pos + 41],
        ]);
        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > cd_end {
            return Err("zip entry metadata extends past central directory".into());
        }
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| "zip archive contains non-UTF-8 entry name".to_string())?;
        if name.is_empty()
            || name.contains('\0')
            || name.starts_with('/')
            || name.starts_with('\\')
            || (name.len() >= 2 && name.as_bytes()[1] == b':')
            || name.split(['/', '\\']).any(|seg| seg == "..")
        {
            return Err(format!("refusing unsafe zip archive entry '{name}'"));
        }
        // Reject Unix symlinks (0o120000), FIFOs (0o010000), devices (0o020000/0o060000), sockets (0o140000)
        let unix_mode = (ext_attr >> 16) & 0o170000;
        if matches!(unix_mode, 0o120000 | 0o010000 | 0o020000 | 0o060000 | 0o140000) {
            return Err(format!(
                "refusing symlink or special file entry '{name}' in zip archive"
            ));
        }
        total_uncomp = total_uncomp.saturating_add(uncomp_size as u64);
        if total_uncomp > max_total_bytes {
            return Err(format!(
                "zip archive uncompressed size ({total_uncomp} bytes) exceeds cap ({max_total_bytes} bytes)"
            ));
        }
        pos = name_end + extra_len + comment_len;
        seen += 1;
    }
    if seen != entry_count {
        return Err("zip central directory entry count mismatch".into());
    }
    Ok(())
}

/// Safely extract a validated `.zip` archive into `extract_dir` (rejecting path traversal,
/// symlinks, special files, and oversized uncompressed outputs, and avoiding PowerShell
/// string interpolation).
pub fn safe_extract_zip(
    archive_bytes: &[u8],
    archive_path: &Path,
    extract_dir: &Path,
    max_total_bytes: u64,
) -> Result<(), String> {
    validate_zip_archive_bytes(archive_bytes, max_total_bytes)?;

    #[cfg(windows)]
    let status = std::process::Command::new("powershell")
        .env("MDT_ARCHIVE_PATH", archive_path)
        .env("MDT_EXTRACT_DIR", extract_dir)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Expand-Archive -LiteralPath $env:MDT_ARCHIVE_PATH -DestinationPath $env:MDT_EXTRACT_DIR -Force",
        ])
        .status()
        .map_err(|e| format!("Expand-Archive failed: {e}"))?;

    #[cfg(not(windows))]
    let status = {
        if std::process::Command::new("unzip")
            .arg("-v")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
        {
            std::process::Command::new("unzip")
                .args(["-q", "-o"])
                .arg(archive_path)
                .arg("-d")
                .arg(extract_dir)
                .status()
                .map_err(|e| format!("unzip failed: {e}"))?
        } else {
            // Safe python3 fallback passing paths via argv/env with per-member checks
            std::process::Command::new("python3")
                .args([
                    "-c",
                    concat!(
                        "import os, sys, zipfile; ",
                        "src, dst = sys.argv[1], os.path.realpath(sys.argv[2]); ",
                        "cap = int(sys.argv[3]); total = 0; ",
                        "zf = zipfile.ZipFile(src); ",
                        "\nfor info in zf.infolist():\n",
                        "    name = info.filename\n",
                        "    if not name or name.startswith(('/', '\\\\')) or '..' in name.replace('\\\\', '/').split('/'): raise SystemExit('unsafe entry')\n",
                        "    if ((info.external_attr >> 16) & 0o170000) == 0o120000: raise SystemExit('symlink entry')\n",
                        "    total += info.file_size\n",
                        "    if total > cap: raise SystemExit('zip bomb')\n",
                        "    target = os.path.realpath(os.path.join(dst, name))\n",
                        "    if not (target == dst or target.startswith(dst + os.sep)): raise SystemExit('escape')\n",
                        "    if info.is_dir(): os.makedirs(target, exist_ok=True)\n",
                        "    else:\n",
                        "        os.makedirs(os.path.dirname(target), exist_ok=True)\n",
                        "        with zf.open(info) as fi, open(target, 'wb') as fo: fo.write(fi.read(cap))\n"
                    ),
                ])
                .arg(archive_path)
                .arg(extract_dir)
                .arg(max_total_bytes.to_string())
                .status()
                .map_err(|e| format!("python3 safe zip extract failed: {e}"))?
        }
    };

    if !status.success() {
        return Err(format!("zip extraction failed (exit {status})"));
    }
    verify_extracted_dir_clean(extract_dir, max_total_bytes)
}

/// Validate a single tar entry path (rejecting traversal, absolute paths, drive prefixes,
/// NUL, and CR/LF control characters).
fn validate_tar_entry_path(entry_path: &str) -> Result<(), String> {
    if entry_path.is_empty()
        || entry_path.starts_with('/')
        || entry_path.starts_with('\\')
        || entry_path.contains('\0')
        || entry_path.contains('\n')
        || entry_path.contains('\r')
        || (entry_path.len() >= 2 && entry_path.as_bytes()[1] == b':')
        || entry_path.split(['/', '\\']).any(|seg| seg == "..")
    {
        return Err(format!("refusing unsafe tar archive entry '{entry_path}'"));
    }
    Ok(())
}

/// Validate GNU (6-column) AND BSD/macOS (9-column) `tar -tvzf` output cross-checked against
/// `tar -tzf` output: strictly allows only regular files (`-`) and directories (`d`), rejects
/// symlinks/hardlinks/devices/FIFOs, rejects newline-filename line desync, and fails closed
/// on any unparseable entry or cumulative uncompressed size exceeding `max_total_bytes`.
pub(crate) fn validate_tar_listing_outputs(
    tv_stdout: &str,
    tz_stdout: &str,
    max_total_bytes: u64,
) -> Result<(), String> {
    let tv_lines: Vec<&str> = tv_stdout
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();
    let tz_lines: Vec<&str> = tz_stdout
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .collect();

    if tv_lines.len() != tz_lines.len() {
        return Err(format!(
            "tar archive listing mismatch (tv={} vs tz={}); possible newline filename or corrupt archive",
            tv_lines.len(),
            tz_lines.len()
        ));
    }

    let mut total_bytes: u64 = 0;
    for (tv_raw, tz_path) in tv_lines.iter().zip(tz_lines.iter()) {
        let trimmed = tv_raw.trim_start();
        let first = trimmed.chars().next().unwrap_or('?');
        // Allow ONLY regular files (`-`) and directories (`d`). Reject `l`, `h`, `c`, `b`, `p`, etc.
        if first != '-' && first != 'd' {
            return Err(format!(
                "refusing non-regular/non-dir entry in tar archive: '{trimmed}'"
            ));
        }

        validate_tar_entry_path(tz_path)?;

        // Ensure `tv_line` ends with the exact `tz_path` (blocks ` -> symlink` / ` link to ...`).
        let prefix = trimmed.strip_suffix(tz_path).ok_or_else(|| {
            format!("refusing tar entry with link/suffix mismatch: '{trimmed}'")
        })?;
        if !prefix.ends_with(char::is_whitespace) {
            return Err(format!(
                "refusing malformed tar listing line: '{trimmed}'"
            ));
        }
        let meta_cols: Vec<&str> = prefix.split_whitespace().collect();
        // GNU tar: `perms owner/group size YYYY-MM-DD HH:MM` (5 metadata columns)
        // BSD/macOS tar: `perms links owner group size Mon DD HH:MM` (8 metadata columns)
        let size_str = if meta_cols.len() == 5 {
            meta_cols[2]
        } else if meta_cols.len() >= 8 && meta_cols[1].parse::<u64>().is_ok() {
            meta_cols[4]
        } else {
            return Err(format!(
                "refusing tar entry with unrecognized metadata column layout ({} cols): '{trimmed}'",
                meta_cols.len()
            ));
        };
        let sz = size_str.parse::<u64>().map_err(|_| {
            format!("refusing tar entry with unparseable size '{size_str}': '{trimmed}'")
        })?;
        total_bytes = total_bytes.saturating_add(sz);
        if total_bytes > max_total_bytes {
            return Err(format!(
                "tar archive uncompressed size ({total_bytes} bytes) exceeds cap ({max_total_bytes} bytes)"
            ));
        }
    }
    Ok(())
}

/// Safely extract a `.tar.gz` archive into `extract_dir`, rejecting path traversal, absolute
/// paths, newline filenames, symlinks/hardlinks/devices/FIFOs, and archive bombs exceeding
/// `max_total_bytes` BEFORE writing to disk.
pub fn safe_extract_tar_gz(
    archive_path: &Path,
    extract_dir: &Path,
    max_total_bytes: u64,
) -> Result<(), String> {
    // Primary path: Python 3 stdlib `tarfile` parses binary tar headers directly (immune to
    // GNU vs BSD/macOS column differences and newline filenames) and enforces a streaming byte cap.
    if std::process::Command::new("python3")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        let out = std::process::Command::new("python3")
            .args([
                "-c",
                concat!(
                    "import os, stat, sys, tarfile\n",
                    "src, dst = sys.argv[1], os.path.realpath(sys.argv[2])\n",
                    "cap = int(sys.argv[3])\n",
                    "os.makedirs(dst, exist_ok=True)\n",
                    "with tarfile.open(src, 'r:gz') as tf:\n",
                    "    members = tf.getmembers()\n",
                    "    declared = 0\n",
                    "    for m in members:\n",
                    "        if not (m.isreg() or m.isdir()):\n",
                    "            raise SystemExit(f'forbidden tar entry type: {m.name}')\n",
                    "        name = m.name\n",
                    "        if not name or '\\x00' in name or '\\n' in name or '\\r' in name:\n",
                    "            raise SystemExit('unsafe tar entry name')\n",
                    "        if name.startswith(('/', '\\\\')) or (len(name) >= 2 and name[1] == ':'):\n",
                    "            raise SystemExit(f'absolute tar entry: {name}')\n",
                    "        if '..' in name.replace('\\\\', '/').split('/'):\n",
                    "            raise SystemExit(f'path traversal tar entry: {name}')\n",
                    "        if m.size < 0:\n",
                    "            raise SystemExit('negative tar member size')\n",
                    "        declared += m.size\n",
                    "        if declared > cap:\n",
                    "            raise SystemExit('tar bomb: declared size exceeds cap')\n",
                    "    written = 0\n",
                    "    for m in members:\n",
                    "        target = os.path.realpath(os.path.join(dst, m.name))\n",
                    "        if not (target == dst or target.startswith(dst + os.sep)):\n",
                    "            raise SystemExit(f'tar entry escaped root: {m.name}')\n",
                    "        if os.path.lexists(target) and os.path.islink(target):\n",
                    "            raise SystemExit(f'refusing symlink target: {m.name}')\n",
                    "        if m.isdir():\n",
                    "            os.makedirs(target, exist_ok=True)\n",
                    "        else:\n",
                    "            os.makedirs(os.path.dirname(target), exist_ok=True)\n",
                    "            fi = tf.extractfile(m)\n",
                    "            if fi is None:\n",
                    "                raise SystemExit(f'cannot read regular member: {m.name}')\n",
                    "            with fi, open(target, 'wb') as fo:\n",
                    "                while True:\n",
                    "                    chunk = fi.read(65536)\n",
                    "                    if not chunk:\n",
                    "                        break\n",
                    "                    written += len(chunk)\n",
                    "                    if written > cap:\n",
                    "                        raise SystemExit('tar bomb: extracted bytes exceed cap')\n",
                    "                    fo.write(chunk)\n",
                    "            mode = 0o755 if (m.mode & 0o111) else 0o644\n",
                    "            os.chmod(target, mode)\n"
                ),
            ])
            .arg(archive_path)
            .arg(extract_dir)
            .arg(max_total_bytes.to_string())
            .output()
            .map_err(|e| format!("python3 safe tar.gz extract failed: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "safe tar.gz extraction rejected archive: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        return verify_extracted_dir_clean(extract_dir, max_total_bytes);
    }

    // Fallback when python3 is unavailable: cross-check `tar -tvzf` and `tar -tzf` (GNU & BSD/macOS safe).
    let list_tv = std::process::Command::new("tar")
        .arg("-tvzf")
        .arg(archive_path)
        .output()
        .map_err(|e| format!("tar -tvzf failed: {e}"))?;
    if !list_tv.status.success() {
        return Err(format!(
            "tar listing (-tvzf) failed: {}",
            String::from_utf8_lossy(&list_tv.stderr).trim()
        ));
    }
    let list_tz = std::process::Command::new("tar")
        .arg("-tzf")
        .arg(archive_path)
        .output()
        .map_err(|e| format!("tar -tzf failed: {e}"))?;
    if !list_tz.status.success() {
        return Err(format!(
            "tar listing (-tzf) failed: {}",
            String::from_utf8_lossy(&list_tz.stderr).trim()
        ));
    }
    validate_tar_listing_outputs(
        &String::from_utf8_lossy(&list_tv.stdout),
        &String::from_utf8_lossy(&list_tz.stdout),
        max_total_bytes,
    )?;
    let status = std::process::Command::new("tar")
        .arg("--no-same-owner")
        .arg("--no-same-permissions")
        .arg("-xzf")
        .arg(archive_path)
        .arg("-C")
        .arg(extract_dir)
        .status()
        .map_err(|e| format!("tar -xzf failed: {e}"))?;
    if !status.success() {
        return Err(format!("tar.gz extraction failed (exit {status})"));
    }
    verify_extracted_dir_clean(extract_dir, max_total_bytes)
}

fn verify_extracted_dir_clean(extract_dir: &Path, max_total_bytes: u64) -> Result<(), String> {
    let canon_root = std::fs::canonicalize(extract_dir)
        .map_err(|e| format!("canonicalize extract dir failed: {e}"))?;
    let mut stack = vec![extract_dir.to_path_buf()];
    let mut total: u64 = 0;
    while let Some(cur) = stack.pop() {
        let entries = std::fs::read_dir(&cur)
            .map_err(|e| format!("scan extracted dir failed: {e}"))?;
        for ent in entries.flatten() {
            let p = ent.path();
            let meta = std::fs::symlink_metadata(&p)
                .map_err(|e| format!("stat extracted file failed: {e}"))?;
            if meta.file_type().is_symlink() {
                return Err(format!("extracted archive contained forbidden symlink '{}'", p.display()));
            }
            let canon = std::fs::canonicalize(&p)
                .map_err(|e| format!("canonicalize extracted entry failed: {e}"))?;
            if !canon.starts_with(&canon_root) {
                return Err(format!("extracted entry '{}' escaped destination root", p.display()));
            }
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
                if total > max_total_bytes {
                    return Err(format!(
                        "extracted archive size ({total} bytes) exceeded cap ({max_total_bytes} bytes)"
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_resolver_blocks_metadata_nat64_teredo_rfc2765_and_ipv4_mapped() {
        let remote = SsrfBlockingResolver::remote();
        let lan = SsrfBlockingResolver::allow_lan();

        // Always blocked in BOTH remote and LAN modes
        for ip_str in [
            "169.254.169.254",
            "100.100.100.200",
            "0.0.0.0",
            "fe80::1",
            "fd00:ec2::254",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "2001:0000:4136:e378:8000:63bf:3fff:fdd2", // Teredo
            "2002:a9fe:a9fe::1",                        // 6to4
            "::ffff:0:169.254.169.254",                 // RFC 2765 SIIT
            "::ffff:169.254.169.254",                   // IPv4-mapped metadata
        ] {
            let ip: IpAddr = ip_str.parse().unwrap();
            assert!(remote.check_ip(ip).is_err(), "remote must block {ip_str}");
            assert!(lan.check_ip(ip).is_err(), "lan must block {ip_str}");
        }

        // Loopback & RFC1918 blocked in remote mode, allowed in LAN mode
        for ip_str in ["127.0.0.1", "10.0.0.5", "192.168.1.10", "::1", "fd12:3456::1", "::ffff:127.0.0.1"] {
            let ip: IpAddr = ip_str.parse().unwrap();
            assert!(remote.check_ip(ip).is_err(), "remote must block {ip_str}");
            assert!(lan.check_ip(ip).is_ok(), "lan must allow {ip_str}");
        }

        // Public IP allowed in both
        let pub_ip: IpAddr = "93.184.216.34".parse().unwrap();
        assert!(remote.check_ip(pub_ip).is_ok());
        assert!(lan.check_ip(pub_ip).is_ok());
    }

    #[test]
    fn endpoint_origin_comparison_detects_scheme_host_and_port_changes() {
        assert!(!endpoint_origin_changed(
            Some("https://vault.example.com:8200/v1"),
            Some("https://VAULT.EXAMPLE.COM:8200/v2")
        ));
        assert!(endpoint_origin_changed(
            Some("https://vault.example.com:8200"),
            Some("https://attacker.example.com:8200")
        ));
        assert!(endpoint_origin_changed(
            Some("https://vault.example.com"),
            Some("http://vault.example.com")
        ));
        assert!(endpoint_origin_changed(
            Some("https://vault.example.com:8200"),
            Some("https://vault.example.com:8201")
        ));
    }

    #[test]
    fn url_path_segment_validation_blocks_traversal_and_query_injection() {
        assert!(validate_url_path_segment("owner", "AlwaysOverScope").is_ok());
        assert!(validate_url_path_segment("owner", "my-org_1.2").is_ok());
        assert!(validate_url_path_segment("owner", "../admin").is_err());
        assert!(validate_url_path_segment("owner", "org/sub").is_err());
        assert!(validate_url_path_segment("owner", "org?x=1").is_err());
        assert!(validate_url_path_segment("owner", "org#frag").is_err());
        assert!(validate_url_path_segment("owner", "org%2fsub").is_err());

        assert!(validate_url_subpath("namespace", "org/sub-group").is_ok());
        assert!(validate_url_subpath("namespace", "org/../secret").is_err());
        assert!(validate_url_subpath("namespace", "org//sub").is_err());
    }

    #[test]
    fn zip_validator_blocks_traversal_absolute_symlink_and_size_cap() {
        // Minimal valid single-entry stored ZIP builder for test vectors
        let build_zip = |name: &str, payload: &[u8], ext_attr: u32| -> Vec<u8> {
            let mut out = Vec::new();
            let local_off = out.len() as u32;
            // Local file header
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(payload);

            let cd_off = out.len() as u32;
            // Central directory header
            out.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            out.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes()); // Unix
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&ext_attr.to_le_bytes());
            out.extend_from_slice(&local_off.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            let cd_size = (out.len() as u32) - cd_off;

            // EOCD
            out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&cd_size.to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        };

        let regular_attr = 0o100755u32 << 16;
        let symlink_attr = 0o120777u32 << 16;
        assert!(validate_zip_archive_bytes(&build_zip("bws", b"hello", regular_attr), 1024).is_ok());
        assert!(validate_zip_archive_bytes(&build_zip("../evil", b"x", regular_attr), 1024).is_err());
        assert!(validate_zip_archive_bytes(&build_zip("/etc/passwd", b"x", regular_attr), 1024).is_err());
        assert!(validate_zip_archive_bytes(&build_zip("link", b"/etc/passwd", symlink_attr), 1024).is_err());
        assert!(validate_zip_archive_bytes(&build_zip("big", &[0u8; 2048], regular_attr), 1024).is_err());
    }

    #[test]
    fn tar_listing_validator_handles_gnu_bsd_and_blocks_symlinks_newlines_and_bombs() {
        // GNU 6-column format
        let gnu_tv = "-rwxr-xr-x user/group 512 2026-12-09 10:00 bin/mdt\ndrwxr-xr-x user/group 0 2026-12-09 10:00 bin/\n";
        let gnu_tz = "bin/mdt\nbin/\n";
        assert!(validate_tar_listing_outputs(gnu_tv, gnu_tz, 1024).is_ok());
        assert!(validate_tar_listing_outputs(gnu_tv, gnu_tz, 256).is_err());

        // BSD/macOS 9-column format
        let bsd_tv = "-rwxr-xr-x  0 root   wheel    512 Dec  9 10:00 bin/mdt\ndrwxr-xr-x  0 root   wheel      0 Dec  9 10:00 bin/\n";
        let bsd_tz = "bin/mdt\nbin/\n";
        assert!(validate_tar_listing_outputs(bsd_tv, bsd_tz, 1024).is_ok());
        assert!(validate_tar_listing_outputs(bsd_tv, bsd_tz, 256).is_err());

        // BSD symlink / traversal / newline filename mismatch must all fail closed
        let bsd_sym = "lrwxr-xr-x  0 root   wheel      0 Dec  9 10:00 bin/pwn -> /etc/passwd\n";
        assert!(validate_tar_listing_outputs(bsd_sym, "bin/pwn\n", 1024).is_err());
        let bsd_trav = "-rwxr-xr-x  0 root   wheel     10 Dec  9 10:00 ../evil\n";
        assert!(validate_tar_listing_outputs(bsd_trav, "../evil\n", 1024).is_err());
        let nl_tv = "-rw-r--r-- user/group 10 2026-12-09 10:00 a\n../evil\n";
        let nl_tz = "a\n../evil\n";
        assert!(validate_tar_listing_outputs(nl_tv, nl_tz, 1024).is_err());
    }

    #[test]
    fn conversation_id_validation_blocks_path_traversal_and_control_chars() {
        assert_eq!(
            validate_conversation_id("0d71055d-83ce-4dca-96f8-60f0a36bfde4").unwrap(),
            "0d71055d-83ce-4dca-96f8-60f0a36bfde4"
        );
        assert_eq!(validate_conversation_id("conv_1.2-abc").unwrap(), "conv_1.2-abc");

        for bad in [
            "",
            " ",
            ".",
            "..",
            ".hidden",
            "../etc/passwd",
            "a/../b",
            "a/b",
            r"a\b",
            "cid\0null",
            "cid\nnewline",
            "cid with space",
            "C:evil",
            "cid?x=1",
            "cid#frag",
            &"a".repeat(161),
        ] {
            assert!(
                validate_conversation_id(bad).is_err(),
                "must reject unsafe conversation_id '{bad:?}'"
            );
        }
    }

    #[test]
    fn percent_encode_query_value_blocks_query_param_injection() {
        assert_eq!(
            percent_encode_query_value("prj_123-abc"),
            "prj_123-abc"
        );
        assert_eq!(
            percent_encode_query_value("prj_1&local_only=false#frag"),
            "prj_1%26local_only%3Dfalse%23frag"
        );
        assert_eq!(
            percent_encode_query_value("prj%26local_only%3Dfalse"),
            "prj%2526local_only%253Dfalse"
        );
    }

    #[test]
    fn agent_env_scrubbing_always_removes_daemon_secrets_and_unrelated_tokens() {
        use metrodeck_protocol::AgentRuntime;

        let ambient = vec![
            "AE_PAIRING_TOKEN".into(),
            "METRODECK_PAIRING_TOKEN".into(),
            "MDT_HUB_REFRESH_TOKEN".into(),
            "AE_CUSTOM_CLIENT_SECRET".into(),
            "METRODECK_SIGNING_SECRET".into(),
            "PATH".into(),
            "HOME".into(),
        ];

        // host-native Claude: keeps ANTHROPIC_API_KEY, scrubs daemon secrets + forge + Gemini/OpenAI
        let claude_native = collect_agent_scrub_env_keys(&ambient, &AgentRuntime::Claude, true);
        assert!(claude_native.iter().any(|k| k == "AE_PAIRING_TOKEN"));
        assert!(claude_native.iter().any(|k| k == "METRODECK_PAIRING_TOKEN"));
        assert!(claude_native.iter().any(|k| k == "MDT_HUB_REFRESH_TOKEN"));
        assert!(claude_native.iter().any(|k| k == "AE_CUSTOM_CLIENT_SECRET"));
        assert!(claude_native.iter().any(|k| k == "METRODECK_SIGNING_SECRET"));
        assert!(claude_native.iter().any(|k| k == "GH_TOKEN"));
        assert!(claude_native.iter().any(|k| k == "OPENAI_API_KEY"));
        assert!(claude_native.iter().any(|k| k == "GEMINI_API_KEY"));
        assert!(!claude_native.iter().any(|k| k == "ANTHROPIC_API_KEY"));

        // Isolated Claude: scrubs ANTHROPIC_API_KEY too
        let claude_iso = collect_agent_scrub_env_keys(&ambient, &AgentRuntime::Claude, false);
        assert!(claude_iso.iter().any(|k| k == "ANTHROPIC_API_KEY"));
        assert!(claude_iso.iter().any(|k| k == "AE_PAIRING_TOKEN"));
    }

    #[tokio::test]
    async fn pinned_peer_ws_connector_blocks_ssrf_and_fails_closed_on_insecure_oidc() {
        use metrodeck_protocol::InfraAuthMode;

        // Metadata / SSRF / non-http schemes must be blocked regardless of auth mode
        for bad_url in [
            "http://169.254.169.254/latest/meta-data",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://[fd00:ec2::254]/api/v1/terminals/t1/ws",
            "http://[::ffff:169.254.169.254]:8420/api/v1/terminals/t1/ws",
            "http://user:pass@127.0.0.1:8420/api/v1/terminals/t1/ws",
            "file:///etc/passwd",
        ] {
            assert!(
                resolve_pinned_peer_ws_addrs(
                    bad_url,
                    InfraAuthMode::Disabled,
                    InfraAuthMode::Disabled,
                    "test-peer",
                )
                .await
                .is_err(),
                "must block SSRF/unsafe peer WS URL: {bad_url}"
            );
        }

        // Plaintext LAN HTTP peer with OIDC auth MUST fail closed (never fail open to ws://)
        let err = resolve_pinned_peer_ws_addrs(
            "http://192.168.1.50:8420/api/v1/terminals/t1/ws",
            InfraAuthMode::Oidc,
            InfraAuthMode::Oidc,
            "lan-oidc-peer",
        )
        .await
        .expect_err("plaintext LAN OIDC peer WS must fail closed");
        assert!(err.contains("insecure") || err.contains("refusing"), "got: {err}");

        // OIDC mode advertised by peer without explicit local OIDC config MUST fail closed
        let err = resolve_pinned_peer_ws_addrs(
            "https://peer.example.com:8420/api/v1/terminals/t1/ws",
            InfraAuthMode::Oidc,
            InfraAuthMode::PairingToken,
            "downgraded-peer",
        )
        .await
        .expect_err("unconfigured OIDC peer WS must fail closed");
        assert!(err.contains("explicit OIDC"), "got: {err}");

        // Loopback disabled peer succeeds and pins exact SocketAddr
        let (_, addrs, is_tls) = resolve_pinned_peer_ws_addrs(
            "http://127.0.0.1:8429/api/v1/terminals/t1/ws",
            InfraAuthMode::Disabled,
            InfraAuthMode::Disabled,
            "local-peer",
        )
        .await
        .expect("loopback disabled peer WS should resolve");
        assert!(!is_tls);
        assert_eq!(addrs, vec!["127.0.0.1:8429".parse::<SocketAddr>().unwrap()]);

        // connect_hardened_peer_ws must fail closed when OIDC or PairingToken peer has no credential
        let tmp = std::env::temp_dir().join(format!("mdt-ws-failclosed-{}", uuid::Uuid::new_v4()));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = crate::state::AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let oidc_peer = crate::peer_federation::PeerDaemon {
            infra_id: "peer-oidc-no-tok".into(),
            infra_name: "peer-oidc-no-tok".into(),
            base_url: "http://127.0.0.1:8429".into(),
            hosts: vec![],
            auth_mode: InfraAuthMode::Oidc,
            configured_auth_mode: InfraAuthMode::Oidc,
            oidc_issuer: None,
        };
        let res = connect_hardened_peer_ws(
            &state,
            &oidc_peer,
            "/api/v1/terminals/t1/ws?cols=80&rows=24",
            PEER_WS_MAX_MESSAGE_BYTES,
        )
        .await;
        assert!(res.is_err(), "OIDC peer WS without credential must fail closed");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
