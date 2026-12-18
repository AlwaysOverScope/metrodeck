//! The single networking policy for MetroDeck Core: which mesh VPNs are connected on this
//! machine, which route to another machine is best, and whether a route is safe for credentials
//! (Google/OIDC ID tokens).
//!
//! Every consumer goes through here: peer federation (sessions, approvals), live collab, infra
//! probing, and the app (via `/api/v1/network/*`). Keep policy changes in this file so they apply
//! everywhere at once.
//!
//! ## When is a route safe for credentials?
//! - `https://…`, or loopback.
//! - Plain `http://` only when **both** hold for every address the host resolves to:
//!   1. the address is inside the network of a mesh VPN that is *connected on this machine*
//!      (Tailscale, NetBird, ZeroTier or WireGuard, each confirmed by its tunnel interface and,
//!      where interface names are ambiguous (macOS `utun*`), by the product being installed);
//!   2. the operating system actually routes that address through that tunnel (the source
//!      address it picks is the tunnel's own address).
//!
//! The second check is what makes this robust: ISP/corporate CGNAT `100.64.0.0/10` on `en0`,
//! a hostile DNS answer pointing at a LAN host, or a Tailscale exit node carrying traffic to a
//! public IP all fail it. Hostnames are resolved once and then pinned ([`pinned_client`]) so DNS
//! can't change the answer between the check and the connection.
//!
//! Plaintext LAN is never safe for credentials. It is still a valid route for traffic that
//! carries none (health probes, pairing-token peers).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::Serialize;

/// A mesh VPN product MetroDeck can recognise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshProduct {
    Tailscale,
    Netbird,
    Zerotier,
    Wireguard,
}

impl MeshProduct {
    pub fn label(self) -> &'static str {
        match self {
            MeshProduct::Tailscale => "Tailscale",
            MeshProduct::Netbird => "NetBird",
            MeshProduct::Zerotier => "ZeroTier",
            MeshProduct::Wireguard => "WireGuard",
        }
    }
}

/// A connected mesh tunnel on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeshTunnel {
    pub product: MeshProduct,
    pub interface: String,
    /// This machine's address on the mesh.
    pub address: Ipv4Addr,
    /// The mesh network peers live in (`network/prefix`).
    pub network: String,
    #[serde(skip)]
    net: (Ipv4Addr, u8),
}

impl MeshTunnel {
    pub fn new(product: MeshProduct, interface: &str, address: Ipv4Addr, net: (Ipv4Addr, u8)) -> Self {
        let masked = mask(net.0, net.1);
        Self {
            product,
            interface: interface.to_string(),
            address,
            network: format!("{masked}/{}", net.1),
            net: (masked, net.1),
        }
    }

    fn contains(&self, ip: Ipv4Addr) -> bool {
        in_net(ip, self.net.0, self.net.1)
    }
}

fn mask(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    if prefix == 0 {
        return Ipv4Addr::UNSPECIFIED;
    }
    let m = u32::MAX << (32 - u32::from(prefix.min(32)));
    Ipv4Addr::from(u32::from(ip) & m)
}

fn in_net(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    mask(ip, prefix) == mask(net, prefix)
}

/// `100.64.0.0/10`: Tailscale's and NetBird's default range, also used by ISP/corporate CGNAT.
pub fn in_cgnat(ip: Ipv4Addr) -> bool {
    in_net(ip, Ipv4Addr::new(100, 64, 0, 0), 10)
}

/// Host names that *look* like a mesh address (MagicDNS / NetBird names, CGNAT literals). A hint
/// for discovery and display only; never a reason to trust a route.
pub fn looks_like_mesh_host(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    if h.ends_with(".ts.net") || h.contains(".netbird.") {
        return true;
    }
    h.parse::<Ipv4Addr>()
        .is_ok_and(|ip| in_cgnat(ip) && !crate::net_security::is_metadata_or_special_v4(ip))
}

fn mesh_hint_for_host(host: &str) -> Option<MeshProduct> {
    let h = host.to_ascii_lowercase();
    if h.ends_with(".ts.net") {
        Some(MeshProduct::Tailscale)
    } else if h.contains(".netbird.") {
        Some(MeshProduct::Netbird)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------------------------

/// Which products are installed, for platforms whose tunnel interface names don't say which
/// product owns them (macOS `utun*`). Linux interface names are specific enough on their own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstalledProducts {
    pub tailscale: bool,
    pub netbird: bool,
    pub zerotier: bool,
    pub wireguard: bool,
}

/// One IPv4 interface address as the OS reports it.
#[derive(Debug, Clone)]
pub struct InterfaceAddr {
    pub name: String,
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub up: bool,
}

/// Decides whether an interface is a mesh tunnel and which network its peers live in.
/// Pure, so every platform's naming rules are testable.
pub fn classify_interface(iface: &InterfaceAddr, installed: InstalledProducts) -> Option<MeshTunnel> {
    if !iface.up || iface.address.is_loopback() {
        return None;
    }
    let name = iface.name.to_ascii_lowercase();
    let ip = iface.address;
    let cgnat = in_cgnat(ip) && !crate::net_security::is_metadata_or_special_v4(ip);
    let own_net = (ip, iface.prefix);
    // Tailscale/NetBird interfaces are often /32: the peers are the whole mesh range.
    let cgnat_net = (Ipv4Addr::new(100, 64, 0, 0), 10);
    let mesh_net = |prefer_cgnat: bool| if prefer_cgnat && cgnat { cgnat_net } else { own_net };

    let product_net = if name.starts_with("tailscale") {
        cgnat.then_some((MeshProduct::Tailscale, cgnat_net))
    } else if name.starts_with("wt") && name[2..].chars().all(|c| c.is_ascii_digit()) {
        Some((MeshProduct::Netbird, mesh_net(iface.prefix >= 24)))
    } else if name.starts_with("zt") {
        Some((MeshProduct::Zerotier, own_net))
    } else if name.starts_with("wg") {
        Some((MeshProduct::Wireguard, own_net))
    } else if name.starts_with("feth") && installed.zerotier {
        // macOS ZeroTier uses fake-ethernet pairs.
        Some((MeshProduct::Zerotier, own_net))
    } else if name.starts_with("utun") {
        // macOS: any VPN may own a utun; only count products that are actually installed, so an
        // unrelated VPN can't pass for a mesh (SRV-R6-M1).
        if cgnat && installed.tailscale {
            Some((MeshProduct::Tailscale, cgnat_net))
        } else if cgnat && installed.netbird {
            Some((MeshProduct::Netbird, cgnat_net))
        } else if !cgnat && installed.wireguard {
            Some((MeshProduct::Wireguard, own_net))
        } else {
            None
        }
    } else {
        None
    }?;
    let (product, net) = product_net;
    // A host route (/32) for non-CGNAT products has no peers to vouch for.
    if net.1 >= 32 {
        return None;
    }
    Some(MeshTunnel::new(product, &iface.name, ip, net))
}

#[cfg(target_os = "macos")]
fn installed_products() -> InstalledProducts {
    use std::path::{Path, PathBuf};
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let group_container = |needle: &str| {
        home.as_ref()
            .map(|h| h.join("Library").join("Group Containers"))
            .and_then(|gc| std::fs::read_dir(gc).ok())
            .is_some_and(|rd| {
                rd.flatten()
                    .any(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains(needle))
            })
    };
    let any = |paths: &[&str]| paths.iter().any(|p| Path::new(p).exists());
    InstalledProducts {
        tailscale: any(&["/var/run/tailscaled.socket", "/Applications/Tailscale.app", "/Library/Tailscale"])
            || group_container("io.tailscale.ipn"),
        netbird: any(&[
            "/Applications/NetBird.app",
            "/var/run/netbird.sock",
            "/usr/local/bin/netbird",
            "/opt/homebrew/bin/netbird",
        ]),
        zerotier: any(&["/Library/Application Support/ZeroTier/One", "/Applications/ZeroTier.app"]),
        wireguard: any(&[
            "/Applications/WireGuard.app",
            "/usr/local/bin/wg",
            "/opt/homebrew/bin/wg",
        ]) || group_container("com.wireguard"),
    }
}

#[cfg(not(target_os = "macos"))]
fn installed_products() -> InstalledProducts {
    // Linux interface names identify the product; nothing to corroborate.
    InstalledProducts { tailscale: true, netbird: true, zerotier: true, wireguard: true }
}

#[cfg(unix)]
fn list_interfaces() -> Vec<InterfaceAddr> {
    let mut out = Vec::new();
    // SAFETY: getifaddrs allocates a linked list we only read and then free exactly once.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null()
                && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET
                && !ifa.ifa_name.is_null()
            {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let address = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                let prefix = if ifa.ifa_netmask.is_null() {
                    32
                } else {
                    let nm = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                    u32::from_be(nm.sin_addr.s_addr).count_ones() as u8
                };
                let flags = ifa.ifa_flags;
                let up = (flags & (libc::IFF_UP as u32)) != 0 && (flags & (libc::IFF_RUNNING as u32)) != 0;
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                out.push(InterfaceAddr { name, address, prefix, up });
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    #[cfg(target_os = "linux")]
    for iface in &mut out {
        // SRV-R6-M1: an explicit `operstate == down` always wins.
        if let Ok(oper) = std::fs::read_to_string(format!("/sys/class/net/{}/operstate", iface.name)) {
            if oper.trim() == "down" {
                iface.up = false;
            }
        }
    }
    out
}

#[cfg(not(unix))]
fn list_interfaces() -> Vec<InterfaceAddr> {
    Vec::new()
}

/// Mesh tunnels reported by the products' own CLIs; used where interfaces can't be listed
/// (Windows) or as a fallback. The routing check still applies to these.
fn cli_reported_tunnels() -> Vec<MeshTunnel> {
    let mut out = Vec::new();
    let ts = crate::infra_registry::detect_tailscale_summary();
    if ts.active {
        if let Some(ip) = ts.ip.as_deref().and_then(|s| s.parse::<Ipv4Addr>().ok()).filter(|ip| in_cgnat(*ip)) {
            out.push(MeshTunnel::new(MeshProduct::Tailscale, "tailscale", ip, (Ipv4Addr::new(100, 64, 0, 0), 10)));
        }
    }
    let nb = crate::infra_registry::detect_netbird_summary();
    if nb.active {
        let ip = nb.ip.as_deref().and_then(|s| s.split('/').next()).and_then(|s| s.parse::<Ipv4Addr>().ok());
        if let Some(ip) = ip.filter(|ip| in_cgnat(*ip)) {
            out.push(MeshTunnel::new(MeshProduct::Netbird, "netbird", ip, (Ipv4Addr::new(100, 64, 0, 0), 10)));
        }
    }
    out
}

fn detect_tunnels() -> Vec<MeshTunnel> {
    let installed = installed_products();
    let interfaces = list_interfaces();
    let mut tunnels: Vec<MeshTunnel> =
        interfaces.iter().filter_map(|i| classify_interface(i, installed)).collect();
    // Linux: a Tailscale netdev explicitly down means Tailscale is off, whatever the CLI says.
    let ts_iface_down = interfaces
        .iter()
        .any(|i| i.name.to_ascii_lowercase().starts_with("tailscale") && !i.up);
    for t in cli_reported_tunnels() {
        if ts_iface_down && t.product == MeshProduct::Tailscale {
            continue;
        }
        if !tunnels.iter().any(|x| x.address == t.address) {
            tunnels.push(t);
        }
    }
    tunnels
}

const SNAPSHOT_TTL: Duration = Duration::from_secs(45);

fn snapshot_cache() -> &'static Mutex<Option<(Instant, Arc<Vec<MeshTunnel>>)>> {
    static C: OnceLock<Mutex<Option<(Instant, Arc<Vec<MeshTunnel>>)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Mesh tunnels connected on this machine (cached for 15 seconds).
pub fn connected_meshes() -> Arc<Vec<MeshTunnel>> {
    let cache = snapshot_cache();
    if let Ok(guard) = cache.lock() {
        if let Some((at, ref tunnels)) = *guard {
            if at.elapsed() < SNAPSHOT_TTL {
                return tunnels.clone();
            }
        }
    }
    let fresh = Arc::new(detect_tunnels());
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

/// Drops the cached snapshot, e.g. after waking from sleep or a network change.
pub fn invalidate() {
    if let Ok(mut guard) = snapshot_cache().lock() {
        *guard = None;
    }
}

/// The source address the OS would use to reach `dest`. No packets are sent: connecting a UDP
/// socket only consults the routing table.
fn egress_source(dest: Ipv4Addr) -> Option<Ipv4Addr> {
    let sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect(SocketAddr::new(IpAddr::V4(dest), 9)).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    }
}

/// The connected mesh that carries traffic to `ip`, if any (see the module docs).
pub fn mesh_route_for_ip(tunnels: &[MeshTunnel], ip: Ipv4Addr, egress: impl Fn(Ipv4Addr) -> Option<Ipv4Addr>) -> Option<MeshProduct> {
    if ip.is_loopback() || crate::net_security::is_metadata_or_special_v4(ip) {
        return None;
    }
    let candidates: Vec<&MeshTunnel> = tunnels.iter().filter(|t| t.contains(ip)).collect();
    if candidates.is_empty() {
        return None;
    }
    let src = egress(ip)?;
    candidates.into_iter().find(|t| t.address == src).map(|t| t.product)
}

// ---------------------------------------------------------------------------------------------
// Assessment and ranking
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    Https,
    Mesh,
    Loopback,
    Lan,
    Public,
    Invalid,
}

/// What MetroDeck thinks of one route to another machine.
#[derive(Debug, Clone, Serialize)]
pub struct RouteAssessment {
    pub url: String,
    pub kind: RouteKind,
    /// The mesh carrying the route, or the mesh a host name suggests (see `credential_safe`).
    pub mesh: Option<MeshProduct>,
    /// Whether Google/OIDC ID tokens may be sent over it.
    pub credential_safe: bool,
    /// Lower is better: HTTPS 0, connected mesh 1, loopback 2, unverified mesh 3, LAN 4, public 5.
    pub rank: u8,
    /// Short human label, e.g. "Tailscale", "LAN".
    pub label: String,
    #[serde(skip)]
    pinned: Option<(String, Vec<SocketAddr>)>,
}

fn label_for(kind: RouteKind, mesh: Option<MeshProduct>, safe: bool) -> String {
    match (kind, mesh) {
        (RouteKind::Https, _) => "HTTPS".into(),
        (RouteKind::Loopback, _) => "This machine".into(),
        (RouteKind::Mesh, Some(m)) if safe => m.label().into(),
        (RouteKind::Mesh, Some(m)) => format!("{} (not connected here)", m.label()),
        (RouteKind::Mesh, None) => "Mesh VPN".into(),
        (RouteKind::Lan, _) => "LAN".into(),
        (RouteKind::Public, _) => "Public HTTP".into(),
        (RouteKind::Invalid, _) => "Invalid".into(),
    }
}

fn assessment(url: &str, kind: RouteKind, mesh: Option<MeshProduct>, safe: bool, pinned: Option<(String, Vec<SocketAddr>)>) -> RouteAssessment {
    let rank = match kind {
        RouteKind::Https => 0,
        RouteKind::Mesh if safe => 1,
        RouteKind::Loopback => 2,
        RouteKind::Mesh => 3,
        RouteKind::Lan => 4,
        RouteKind::Public => 5,
        RouteKind::Invalid => 9,
    };
    RouteAssessment {
        url: url.to_string(),
        kind,
        mesh,
        credential_safe: safe,
        rank,
        label: label_for(kind, mesh, safe),
        pinned,
    }
}

fn is_lan_ip(ip: IpAddr) -> bool {
    crate::net_security::is_private_or_loopback_ip(ip) && !crate::net_security::is_metadata_or_special_ip(ip)
}

fn is_lan_name(host: &str) -> bool {
    host.ends_with(".local") || host.ends_with(".lan") || host.ends_with(".home.arpa") || !host.contains('.')
}

struct Parsed {
    scheme: String,
    host: String,
    port: u16,
}

fn parse(url: &str) -> Option<Parsed> {
    let p = reqwest::Url::parse(url.trim()).ok()?;
    if !matches!(p.scheme(), "http" | "https" | "ws" | "wss") {
        return None;
    }
    let host = p
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    Some(Parsed { scheme: p.scheme().to_string(), port: p.port_or_known_default().unwrap_or(80), host })
}

fn assess_ip(url: &str, ip: IpAddr, port: u16, tunnels: &[MeshTunnel], egress: &dyn Fn(Ipv4Addr) -> Option<Ipv4Addr>) -> RouteAssessment {
    if ip.is_loopback() || matches!(ip, IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())) {
        return assessment(url, RouteKind::Loopback, None, true, None);
    }
    if let IpAddr::V4(v4) = ip {
        if let Some(product) = mesh_route_for_ip(tunnels, v4, egress) {
            return assessment(url, RouteKind::Mesh, Some(product), true, Some((v4.to_string(), vec![SocketAddr::new(ip, port)])));
        }
        if in_cgnat(v4) && !crate::net_security::is_metadata_or_special_v4(v4) {
            return assessment(url, RouteKind::Mesh, None, false, None);
        }
    }
    if is_lan_ip(ip) {
        assessment(url, RouteKind::Lan, None, false, None)
    } else {
        assessment(url, RouteKind::Public, None, false, None)
    }
}

/// Assessment without DNS: IP literals, HTTPS and `localhost` are judged fully; other host names
/// are classified by their suffix and never credential-safe (use [`assess`] for those).
pub fn assess_sync(url: &str) -> RouteAssessment {
    assess_sync_with(url, &connected_meshes(), &egress_source)
}

fn assess_sync_with(url: &str, tunnels: &[MeshTunnel], egress: &dyn Fn(Ipv4Addr) -> Option<Ipv4Addr>) -> RouteAssessment {
    let Some(p) = parse(url) else {
        return assessment(url, RouteKind::Invalid, None, false, None);
    };
    if p.scheme == "https" || p.scheme == "wss" {
        return assessment(url, RouteKind::Https, mesh_hint_for_host(&p.host), true, None);
    }
    if p.host == "localhost" {
        return assessment(url, RouteKind::Loopback, None, true, None);
    }
    if let Ok(ip) = p.host.parse::<IpAddr>() {
        return assess_ip(url, ip, p.port, tunnels, egress);
    }
    if let Some(m) = mesh_hint_for_host(&p.host) {
        return assessment(url, RouteKind::Mesh, Some(m), false, None);
    }
    if is_lan_name(&p.host) {
        assessment(url, RouteKind::Lan, None, false, None)
    } else {
        assessment(url, RouteKind::Public, None, false, None)
    }
}

/// Full assessment, resolving host names. A name is credential-safe only when **every** address
/// it resolves to is carried by a connected mesh; those addresses are pinned for the connection.
pub async fn assess(url: &str) -> RouteAssessment {
    let tunnels = connected_meshes();
    let base = assess_sync_with(url, &tunnels, &egress_source);
    if base.credential_safe || base.kind == RouteKind::Invalid {
        return base;
    }
    let Some(p) = parse(url) else { return base };
    if p.host.parse::<IpAddr>().is_ok() {
        return base;
    }
    let Ok(Ok(addrs)) =
        tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host((p.host.as_str(), p.port))).await
    else {
        return base;
    };
    let addrs: Vec<SocketAddr> = addrs.collect();
    let mut product = None;
    for a in &addrs {
        let IpAddr::V4(v4) = a.ip() else { return base };
        match mesh_route_for_ip(&tunnels, v4, egress_source) {
            Some(m) => product = product.or(Some(m)),
            None => return base,
        }
    }
    match product {
        Some(m) if !addrs.is_empty() => assessment(url, RouteKind::Mesh, Some(m), true, Some((p.host, addrs))),
        _ => base,
    }
}

/// Whether the desktop app's web view would refuse this URL: plaintext (`http`/`ws`) to a host
/// *name*. macOS App Transport Security blocks cleartext WebKit loads and WebSockets to names
/// such as `node.tailnet.ts.net`, but lets IP literals through. A mesh tunnel already encrypts
/// the traffic, so among otherwise equal routes the app should be handed the IP form.
pub fn webview_blocks_plaintext(url: &str) -> bool {
    let Some(p) = parse(url) else { return false };
    matches!(p.scheme.as_str(), "http" | "ws")
        && p.host.parse::<IpAddr>().is_err()
        && p.host != "localhost"
}

/// Sort key shared by every ranking: route rank, then routes the app's web view can open.
fn order_key(a: &RouteAssessment) -> (u8, bool) {
    (a.rank, webview_blocks_plaintext(&a.url))
}

/// Ranks routes best-first, dropping duplicates. Within a rank, routes the web view can open come
/// first ([`webview_blocks_plaintext`]); otherwise the given order is kept.
pub async fn rank(urls: &[String]) -> Vec<RouteAssessment> {
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<String> = urls
        .iter()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty() && seen.insert(u.to_ascii_lowercase()))
        .collect();
    let mut out = futures_util::future::join_all(unique.iter().map(|u| assess(u))).await;
    out.sort_by_key(order_key);
    out
}

/// [`rank`] without DNS, for synchronous callers.
pub fn rank_sync(urls: &[String]) -> Vec<RouteAssessment> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<RouteAssessment> = urls
        .iter()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty() && seen.insert(u.to_ascii_lowercase()))
        .map(|u| assess_sync(&u))
        .collect();
    out.sort_by_key(order_key);
    out
}

// ---------------------------------------------------------------------------------------------
// Credential transport
// ---------------------------------------------------------------------------------------------

/// A route verified safe for credentials. Mesh routes carry the pinned addresses that were
/// verified, so the connection can't be redirected by DNS afterwards.
#[derive(Debug, Clone)]
pub enum CredentialTransport {
    HttpsOrLoopback,
    PinnedMesh { product: MeshProduct, host: String, addrs: Vec<SocketAddr> },
}

/// The verified transport for sending credentials to `url`, or `None` if it isn't safe.
pub async fn credential_transport(url: &str) -> Option<CredentialTransport> {
    let a = assess(url).await;
    if !a.credential_safe {
        return None;
    }
    match (a.kind, a.pinned) {
        (RouteKind::Mesh, Some((host, addrs))) => Some(CredentialTransport::PinnedMesh {
            product: a.mesh.unwrap_or(MeshProduct::Tailscale),
            host,
            addrs,
        }),
        (RouteKind::Mesh, None) => None,
        _ => Some(CredentialTransport::HttpsOrLoopback),
    }
}

/// Whether `url` is an encrypted kind of route (HTTPS or a mesh VPN address), judged from the
/// URL alone. A *preference* (e.g. which of a machine's own addresses to advertise first), never
/// a trust decision: the connecting side still runs [`credential_transport`].
pub fn is_encrypted_route_hint(url: &str) -> bool {
    matches!(assess_sync(url).kind, RouteKind::Https | RouteKind::Mesh)
}

/// Synchronous credential check (no DNS): see [`assess_sync`].
pub fn credential_safe_sync(url: &str) -> bool {
    assess_sync(url).credential_safe
}

#[derive(Debug, Clone)]
struct PinnedResolver {
    expected_host: String,
    pinned: Vec<SocketAddr>,
}

impl Resolve for PinnedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let req = name
            .as_str()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let expected = self.expected_host.clone();
        let addrs = self.pinned.clone();
        Box::pin(async move {
            if !req.eq_ignore_ascii_case(&expected) || addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("pinned resolver rejected host '{req}' (expected '{expected}')"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// An HTTP client bound to a verified mesh route (no redirects; DNS pinned). `None` for
/// HTTPS/loopback, where the default client is fine.
type PinnedClientKey = (String, Vec<SocketAddr>, u64);
type PinnedClientCache = Mutex<std::collections::HashMap<PinnedClientKey, (Instant, reqwest::Client)>>;

fn pinned_client_cache() -> &'static PinnedClientCache {
    static CACHE: OnceLock<PinnedClientCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

const PINNED_CLIENT_TTL: Duration = Duration::from_secs(10 * 60);

pub fn pinned_client(transport: &CredentialTransport, timeout: Duration) -> Option<reqwest::Client> {
    match transport {
        CredentialTransport::HttpsOrLoopback => None,
        CredentialTransport::PinnedMesh { host, addrs, .. } => {
            let key: PinnedClientKey = (host.clone(), addrs.clone(), timeout.as_millis() as u64);
            let now = Instant::now();
            if let Ok(guard) = pinned_client_cache().lock() {
                if let Some((at, client)) = guard.get(&key) {
                    if now.saturating_duration_since(*at) < PINNED_CLIENT_TTL {
                        return Some(client.clone());
                    }
                }
            }
            let built = reqwest::Client::builder()
                .timeout(timeout)
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(Arc::new(PinnedResolver {
                    expected_host: host.clone(),
                    pinned: addrs.clone(),
                }))
                .build()
                .ok()?;
            if let Ok(mut guard) = pinned_client_cache().lock() {
                guard.retain(|_, (at, _)| now.saturating_duration_since(*at) < PINNED_CLIENT_TTL);
                if guard.len() >= 16 {
                    guard.clear();
                }
                guard.insert(key, (now, built.clone()));
            }
            Some(built)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// HTTP API (for the app, so it never keeps its own copy of these rules)
// ---------------------------------------------------------------------------------------------

/// `GET /api/v1/network/status`: mesh VPNs connected on this machine.
pub async fn api_network_status() -> axum::Json<serde_json::Value> {
    invalidate();
    let meshes = connected_meshes();
    axum::Json(serde_json::json!({ "ok": true, "meshes": &*meshes }))
}

#[derive(Debug, serde::Deserialize)]
pub struct RankRequest {
    pub urls: Vec<String>,
}

/// `POST /api/v1/network/rank`: ranks candidate URLs best-first with the reason for each.
pub async fn api_network_rank(
    axum::Json(req): axum::Json<RankRequest>,
) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, axum::Json<serde_json::Value>)> {
    if req.urls.len() > 64 {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "ok": false, "error": "at most 64 urls" })),
        ));
    }
    let routes = rank(&req.urls).await;
    Ok(axum::Json(serde_json::json!({ "ok": true, "routes": routes })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iface(name: &str, ip: [u8; 4], prefix: u8) -> InterfaceAddr {
        InterfaceAddr { name: name.into(), address: Ipv4Addr::from(ip), prefix, up: true }
    }
    const ALL: InstalledProducts = InstalledProducts { tailscale: true, netbird: true, zerotier: true, wireguard: true };
    const NONE: InstalledProducts = InstalledProducts { tailscale: false, netbird: false, zerotier: false, wireguard: false };

    #[test]
    fn each_product_is_recognised_by_its_tunnel() {
        let ts = classify_interface(&iface("tailscale0", [100, 101, 132, 27], 32), NONE).unwrap();
        assert_eq!((ts.product, ts.network.as_str()), (MeshProduct::Tailscale, "100.64.0.0/10"));
        let nb = classify_interface(&iface("wt0", [100, 92, 4, 7], 16), NONE).unwrap();
        assert_eq!((nb.product, nb.network.as_str()), (MeshProduct::Netbird, "100.92.0.0/16"), "the account network, not all of CGNAT");
        let zt = classify_interface(&iface("ztabcdef12", [10, 147, 17, 5], 24), NONE).unwrap();
        assert_eq!((zt.product, zt.network.as_str()), (MeshProduct::Zerotier, "10.147.17.0/24"));
        let wg = classify_interface(&iface("wg0", [10, 8, 0, 2], 24), NONE).unwrap();
        assert_eq!((wg.product, wg.network.as_str()), (MeshProduct::Wireguard, "10.8.0.0/24"));
        // macOS: utun owner comes from what's installed.
        let mac_ts = classify_interface(&iface("utun4", [100, 101, 132, 27], 32), InstalledProducts { tailscale: true, ..NONE }).unwrap();
        assert_eq!(mac_ts.product, MeshProduct::Tailscale);
        let mac_nb = classify_interface(&iface("utun5", [100, 92, 4, 7], 32), InstalledProducts { netbird: true, ..NONE }).unwrap();
        assert_eq!(mac_nb.product, MeshProduct::Netbird);
        let mac_wg = classify_interface(&iface("utun6", [10, 8, 0, 2], 24), InstalledProducts { wireguard: true, ..NONE }).unwrap();
        assert_eq!(mac_wg.product, MeshProduct::Wireguard);
        let mac_zt = classify_interface(&iface("feth1234", [10, 147, 17, 5], 24), InstalledProducts { zerotier: true, ..NONE }).unwrap();
        assert_eq!(mac_zt.product, MeshProduct::Zerotier);
    }

    #[test]
    fn non_mesh_interfaces_never_count() {
        // ISP/corporate CGNAT on a physical interface.
        assert!(classify_interface(&iface("en0", [100, 101, 132, 27], 10), ALL).is_none());
        assert!(classify_interface(&iface("eth0", [100, 70, 1, 1], 10), ALL).is_none());
        // An unrelated macOS VPN on utun when nothing matching is installed (SRV-R6-M1).
        assert!(classify_interface(&iface("utun2", [100, 101, 1, 1], 32), NONE).is_none());
        assert!(classify_interface(&iface("utun3", [10, 8, 0, 2], 24), NONE).is_none());
        // Down interfaces, Docker bridges, host routes.
        let mut down = iface("tailscale0", [100, 101, 1, 1], 32);
        down.up = false;
        assert!(classify_interface(&down, ALL).is_none());
        assert!(classify_interface(&iface("docker0", [172, 17, 0, 1], 16), ALL).is_none());
        assert!(classify_interface(&iface("wg0", [10, 8, 0, 2], 32), ALL).is_none());
    }

    fn tunnels() -> Vec<MeshTunnel> {
        vec![
            MeshTunnel::new(MeshProduct::Tailscale, "utun4", Ipv4Addr::new(100, 101, 132, 27), (Ipv4Addr::new(100, 64, 0, 0), 10)),
            MeshTunnel::new(MeshProduct::Zerotier, "zt0", Ipv4Addr::new(10, 147, 17, 5), (Ipv4Addr::new(10, 147, 17, 0), 24)),
        ]
    }

    /// Routing table stand-in: mesh ranges go through the tunnels, everything else through en0.
    fn routes(ip: Ipv4Addr) -> Option<Ipv4Addr> {
        if in_cgnat(ip) {
            Some(Ipv4Addr::new(100, 101, 132, 27))
        } else if in_net(ip, Ipv4Addr::new(10, 147, 17, 0), 24) {
            Some(Ipv4Addr::new(10, 147, 17, 5))
        } else {
            Some(Ipv4Addr::new(192, 168, 50, 189))
        }
    }

    #[test]
    fn credentials_only_go_where_a_connected_mesh_carries_the_traffic() {
        let t = tunnels();
        let a = |u: &str| assess_sync_with(u, &t, &routes);
        assert!(a("https://homelab.example.com").credential_safe);
        assert!(a("http://127.0.0.1:8420").credential_safe);
        assert!(a("http://localhost:8420").credential_safe);
        let ts = a("http://100.86.10.5:8420");
        assert!(ts.credential_safe && ts.mesh == Some(MeshProduct::Tailscale) && ts.rank == 1, "{ts:?}");
        let zt = a("http://10.147.17.9:8420");
        assert!(zt.credential_safe && zt.mesh == Some(MeshProduct::Zerotier), "{zt:?}");
        // Plaintext LAN: never.
        let lan = a("http://192.168.77.95:8420");
        assert!(!lan.credential_safe && lan.kind == RouteKind::Lan && lan.rank == 4);
        // Cloud metadata inside CGNAT: never.
        assert!(!a("http://100.100.100.200:8430").credential_safe);
        // Range edges.
        assert!(!a("http://100.63.255.255:8430").credential_safe);
        assert!(!a("http://100.128.0.1:8430").credential_safe);
        // A mesh name without DNS is a hint only.
        let name = a("http://labhost.tail1234.ts.net:8420");
        assert!(!name.credential_safe && name.mesh == Some(MeshProduct::Tailscale) && name.rank == 3);
        assert!(!a("http://localhost.evil.com:8420").credential_safe);
    }

    #[test]
    fn the_routing_table_must_agree() {
        let t = tunnels();
        // In range, but the OS would send it out en0 (CGNAT ISP, or Tailscale not routing it).
        let via_en0 = |_: Ipv4Addr| Some(Ipv4Addr::new(192, 168, 50, 189));
        assert!(!assess_sync_with("http://100.86.10.5:8420", &t, &via_en0).credential_safe);
        // Exit node: a public IP routed through the tunnel is outside the mesh range.
        let via_tunnel = |_: Ipv4Addr| Some(Ipv4Addr::new(100, 101, 132, 27));
        assert!(!assess_sync_with("http://93.184.216.34", &t, &via_tunnel).credential_safe);
        // No connected mesh at all.
        assert!(!assess_sync_with("http://100.86.10.5:8420", &[], &routes).credential_safe);
    }

    #[test]
    fn ranking_prefers_https_then_mesh_then_lan() {
        let t = tunnels();
        let mut v: Vec<RouteAssessment> = [
            "http://192.168.77.95:8420",
            "http://203.0.113.5:8420",
            "http://100.86.10.5:8420",
            "https://homelab.example.com",
        ]
        .iter()
        .map(|u| assess_sync_with(u, &t, &routes))
        .collect();
        v.sort_by_key(|a| a.rank);
        let order: Vec<&str> = v.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(order, ["HTTPS", "Tailscale", "LAN", "Public HTTP"]);
    }

    #[test]
    fn equal_routes_prefer_what_the_app_web_view_can_open() {
        // macOS ATS blocks plaintext WebSockets to host names but not to IP literals.
        assert!(webview_blocks_plaintext("http://labhost.tail.ts.net:8420"));
        assert!(webview_blocks_plaintext("ws://homelab.lan:8420"));
        assert!(!webview_blocks_plaintext("http://100.86.10.5:8420"));
        assert!(!webview_blocks_plaintext("http://[fd7a:115c:a1e0::1]:8420"));
        assert!(!webview_blocks_plaintext("http://localhost:8420"));
        assert!(!webview_blocks_plaintext("https://labhost.tail.ts.net"));

        let t = tunnels();
        let mut v: Vec<RouteAssessment> = ["http://labhost.tail.ts.net:8420", "http://100.86.10.5:8420"]
            .iter()
            .map(|u| {
                let a = assess_sync_with(u, &t, &routes);
                // Stand in for the DNS-pinned assessment of the MagicDNS name.
                if a.url.contains("ts.net") {
                    return assessment(&a.url, RouteKind::Mesh, Some(MeshProduct::Tailscale), true, None);
                }
                a
            })
            .collect();
        assert_eq!(v[0].rank, v[1].rank);
        v.sort_by_key(order_key);
        assert_eq!(v[0].url, "http://100.86.10.5:8420");
    }

    /// Opt-in live check on a machine on a mesh: `MD_EXPECT_MESH_URL=http://<peer>:8420`.
    #[tokio::test]
    #[ignore]
    async fn live_mesh_route_is_recognised() {
        let Ok(url) = std::env::var("MD_EXPECT_MESH_URL") else { return };
        let a = assess(&url).await;
        assert!(a.credential_safe, "{a:?} with meshes {:?}", connected_meshes());
        assert!(matches!(credential_transport(&url).await, Some(CredentialTransport::PinnedMesh { .. })));
    }

    /// Networking policy has one home. Re-implementing mesh/CGNAT trust checks elsewhere is how
    /// the app and Core ended up disagreeing about routes; route new checks through this module.
    #[test]
    fn mesh_trust_rules_live_only_in_net_routes() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let patterns = ["ends_with(\".ts.net\")", "(64..=127).contains", "& 0xc0) == 64"];
        let mut offenders = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("net_routes.rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for p in patterns {
                        if text.contains(p) {
                            offenders.push(format!("{} contains {p}", path.display()));
                        }
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "use crate::net_routes instead: {offenders:#?}");
    }
}
