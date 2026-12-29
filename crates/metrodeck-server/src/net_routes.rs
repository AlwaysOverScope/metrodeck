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

/// Tailscale's CGNAT IPv6 ULA range (`fd7a:115c:a1e0::/48`).
pub fn in_tailscale_ula_v6(ip: std::net::Ipv6Addr) -> bool {
    let segs = ip.segments();
    segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0
}

/// Host names that *look* like a mesh address (MagicDNS / NetBird names, CGNAT literals). A hint
/// for discovery and display only; never a reason to trust a route.
pub fn looks_like_mesh_host(host: &str) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h.ends_with(".ts.net")
        || h.ends_with(".netbird.cloud")
        || h.ends_with(".netbird.selfhosted")
    {
        return true;
    }
    h.parse::<Ipv4Addr>()
        .is_ok_and(|ip| in_cgnat(ip) && !crate::net_security::is_metadata_or_special_v4(ip))
}

fn mesh_hint_for_host(host: &str) -> Option<MeshProduct> {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.ends_with(".ts.net") {
        Some(MeshProduct::Tailscale)
    } else if h.ends_with(".netbird.cloud") || h.ends_with(".netbird.selfhosted") {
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
    /// True when the same interface also carries a Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`).
    pub has_tailscale_ula_v6: bool,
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
        (cgnat || iface.has_tailscale_ula_v6).then_some((MeshProduct::Tailscale, cgnat_net))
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
        // Security (NET-R7-H1): On macOS, arbitrary VPNs (OpenVPN, corporate Cisco/GlobalProtect,
        // iCloud Private Relay) create `utun*` interfaces. Never classify non-CGNAT `utun*`
        // tunnels as Tailscale/NetBird/WireGuard merely because an app exists on disk.
        // Accept a `utun*` as Tailscale when:
        //   1. Kernel `getifaddrs` shows BOTH a `100.64.0.0/10` CGNAT IPv4 AND Tailscale's
        //      unique `fd7a:115c:a1e0::/48` IPv6 ULA on the exact same UP|RUNNING `utun*`
        //      (self-corroborating even for Standalone System Extensions where `pgrep` may not
        //      match or be permitted), OR
        //   2. Either CGNAT or Tailscale ULA is present AND an active Tailscale daemon/extension
        //      is corroborated via `installed.tailscale`.
        if (cgnat && iface.has_tailscale_ula_v6)
            || ((cgnat || iface.has_tailscale_ula_v6) && installed.tailscale)
        {
            Some((MeshProduct::Tailscale, cgnat_net))
        } else if cgnat && installed.netbird {
            Some((MeshProduct::Netbird, cgnat_net))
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

/// Processes that carry a running Tailscale tunnel on macOS. Only the open-source CLI build runs
/// `tailscaled` with a socket; the Tailscale apps run the tunnel in a network extension instead:
/// the standalone app as `io.tailscale.ipn.macsys.network-extension`, the App Store app as
/// `io.tailscale.ipn.macos.network-extension` (older App Store builds: `IPNExtension`).
/// Missing one makes a live Tailscale route look untrusted, and peers stop syncing over it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MACOS_TAILSCALE_PROCESSES: &[&str] = &[
    "tailscaled",
    "io.tailscale.ipn.macsys.network-extension",
    "io.tailscale.ipn.macos.network-extension",
    "IPNExtension",
];

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MACOS_NETBIRD_PROCESSES: &[&str] = &[
    "netbird",
    "netbirdd",
    "netbird-ui",
    "io.netbird.client.network-extension",
];

/// Escapes POSIX ERE metacharacters for `pgrep -f` matching.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn escape_posix_ere(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if matches!(ch, '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Builds `(flag, pattern)` for macOS `pgrep`.
///
/// Darwin's `kinfo_proc.kp_proc.p_comm` is truncated to `MAXCOMLEN - 1` (15 bytes), so
/// `pgrep -x` can NEVER match long System/Network Extension binary names like
/// `io.tailscale.ipn.macsys.network-extension` (41 bytes). Use `-x` for short exact names
/// (`<= 15` bytes) and anchored `-f` for longer executable names.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_pgrep_flag_and_pattern(proc_name: &str) -> (&'static str, String) {
    if proc_name.len() <= 15 {
        ("-x", proc_name.to_string())
    } else {
        ("-f", format!("(^|/){}($| )", escape_posix_ere(proc_name)))
    }
}

#[cfg(target_os = "macos")]
fn macos_pgrep_bin() -> &'static str {
    if std::path::Path::new("/usr/bin/pgrep").is_file() {
        "/usr/bin/pgrep"
    } else {
        "pgrep"
    }
}

#[cfg(target_os = "macos")]
fn is_macos_daemon_running(proc_name: &str) -> bool {
    let (flag, pattern) = macos_pgrep_flag_and_pattern(proc_name);
    std::process::Command::new(macos_pgrep_bin())
        .args([flag, &pattern])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn is_macos_process_matching(pattern: &str) -> bool {
    std::process::Command::new(macos_pgrep_bin())
        .args(["-f", pattern])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn installed_products() -> InstalledProducts {
    use std::path::Path;
    // Security (NET-R7-H1): Require active daemon socket or running daemon/extension process
    // corroboration rather than merely checking whether `/Applications/*.app` exists on disk.
    // Cover all macOS Tailscale distributions: Homebrew/OSS (`tailscaled`), Mac App Store
    // (`io.tailscale.ipn.macos.network-extension` / `IPNExtension`), and Standalone `.dmg`/`.pkg`
    // System Extension (`io.tailscale.ipn.macsys.network-extension`).
    let tailscale = Path::new("/var/run/tailscaled.socket").exists()
        || Path::new("/var/run/tailscale/tailscaled.sock").exists()
        || MACOS_TAILSCALE_PROCESSES.iter().any(|p| is_macos_daemon_running(p))
        || is_macos_process_matching("io\\.tailscale\\.ipn");
    let netbird = Path::new("/var/run/netbird.sock").exists()
        || MACOS_NETBIRD_PROCESSES.iter().any(|p| is_macos_daemon_running(p))
        || is_macos_process_matching("io\\.netbird\\.client")
        || is_macos_process_matching("NetBird\\.app/Contents/MacOS");
    let zerotier = Path::new("/Library/Application Support/ZeroTier/One/zerotier-one.pid").exists()
        || is_macos_daemon_running("zerotier-one");
    let wireguard = std::fs::read_dir("/var/run/wireguard")
        .ok()
        .is_some_and(|rd| {
            rd.flatten()
                .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("sock"))
        })
        || is_macos_daemon_running("wireguard-go")
        || is_macos_daemon_running("WireGuardNetworkExtension");
    InstalledProducts {
        tailscale,
        netbird,
        zerotier,
        wireguard,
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
    let mut ts_ula_ifaces = std::collections::HashSet::new();
    // SAFETY: getifaddrs allocates a linked list we only read and then free exactly once.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
                let family = i32::from((*ifa.ifa_addr).sa_family);
                let flags = ifa.ifa_flags;
                let up = (flags & (libc::IFF_UP as u32)) != 0
                    && (flags & (libc::IFF_RUNNING as u32)) != 0;
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name)
                    .to_string_lossy()
                    .into_owned();
                if family == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let address = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    let prefix = if ifa.ifa_netmask.is_null() {
                        32
                    } else {
                        let nm = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                        u32::from_be(nm.sin_addr.s_addr).count_ones() as u8
                    };
                    out.push(InterfaceAddr {
                        name,
                        address,
                        prefix,
                        up,
                        has_tailscale_ula_v6: false,
                    });
                } else if family == libc::AF_INET6 && up {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let v6 = std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    if in_tailscale_ula_v6(v6) {
                        ts_ula_ifaces.insert(name);
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    for iface in &mut out {
        if ts_ula_ifaces.contains(&iface.name) {
            iface.has_tailscale_ula_v6 = true;
        }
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

/// Pure helper converting CLI-verified Tailscale/NetBird summaries into `MeshTunnel`s.
/// Security (NET-R7-H1): ONLY trusts a genuine CLI-verified `BackendState == "Running"`
/// Tailscale tunnel (`ts.cli_verified == true`), NEVER the CGNAT interface fallback!
fn cli_reported_tunnels_from(
    ts: &crate::infra_registry::TailscaleSummary,
    nb: &crate::infra_registry::NetbirdSummary,
) -> Vec<MeshTunnel> {
    let mut out = Vec::new();
    if ts.active && ts.cli_verified {
        if let Some(ip) = ts
            .ip
            .as_deref()
            .and_then(|s| s.parse::<Ipv4Addr>().ok())
            .filter(|ip| in_cgnat(*ip) && !crate::net_security::is_metadata_or_special_v4(*ip))
        {
            out.push(MeshTunnel::new(
                MeshProduct::Tailscale,
                "tailscale",
                ip,
                (Ipv4Addr::new(100, 64, 0, 0), 10),
            ));
        }
    }
    if nb.active {
        let ip = nb
            .ip
            .as_deref()
            .and_then(|s| s.split('/').next())
            .and_then(|s| s.parse::<Ipv4Addr>().ok());
        if let Some(ip) =
            ip.filter(|ip| in_cgnat(*ip) && !crate::net_security::is_metadata_or_special_v4(*ip))
        {
            out.push(MeshTunnel::new(
                MeshProduct::Netbird,
                "netbird",
                ip,
                (Ipv4Addr::new(100, 64, 0, 0), 10),
            ));
        }
    }
    out
}

/// Mesh tunnels reported by the products' own CLIs; used where interfaces can't be listed
/// (Windows) or as a fallback. The routing check still applies to these.
///
/// When `force_fresh` is true (used during cache refreshes and empty-mesh recovery), runs the
/// synchronous CLI probe directly instead of the SWR wrapper so an expired `net_routes` snapshot
/// can never re-stamp a stale `active: false` result for another full TTL window.
fn cli_reported_tunnels_inner(force_fresh: bool) -> Vec<MeshTunnel> {
    let (ts, nb) = if force_fresh {
        (
            crate::infra_registry::refresh_tailscale_summary_sync(),
            crate::infra_registry::refresh_netbird_summary_sync(),
        )
    } else {
        (
            crate::infra_registry::detect_tailscale_summary(),
            crate::infra_registry::detect_netbird_summary(),
        )
    };
    cli_reported_tunnels_from(&ts, &nb)
}

fn detect_tunnels_inner(force_fresh_cli: bool) -> Vec<MeshTunnel> {
    let installed = installed_products();
    let interfaces = list_interfaces();
    let mut tunnels: Vec<MeshTunnel> =
        interfaces.iter().filter_map(|i| classify_interface(i, installed)).collect();
    // On Unix (Linux/macOS), `getifaddrs` already enumerates every active tunnel interface
    // directly from the kernel in microseconds; fall back to CLI-verified probing only if
    // `getifaddrs` returned nothing, on non-Unix platforms (Windows), or on macOS when an
    // active CGNAT `utun*` exists but process corroboration missed the tunnel.
    #[cfg(target_os = "macos")]
    let need_cli = interfaces.is_empty()
        || (tunnels.is_empty()
            && interfaces
                .iter()
                .any(|i| i.up && i.name.to_ascii_lowercase().starts_with("utun") && in_cgnat(i.address)));
    #[cfg(all(unix, not(target_os = "macos")))]
    let need_cli = interfaces.is_empty();
    #[cfg(not(unix))]
    let need_cli = true;
    if need_cli {
        // Linux: a Tailscale netdev explicitly down means Tailscale is off, whatever the CLI says.
        let ts_iface_down = interfaces
            .iter()
            .any(|i| i.name.to_ascii_lowercase().starts_with("tailscale") && !i.up);
        for t in cli_reported_tunnels_inner(force_fresh_cli) {
            if ts_iface_down && t.product == MeshProduct::Tailscale {
                continue;
            }
            if !tunnels.iter().any(|x| x.address == t.address) {
                tunnels.push(t);
            }
        }
    }
    tunnels
}

fn detect_tunnels() -> Vec<MeshTunnel> {
    detect_tunnels_inner(false)
}

const SNAPSHOT_TTL: Duration = Duration::from_secs(45);
/// Short negative TTL when no mesh VPN tunnel was detected so waking from sleep or reconnecting
/// Tailscale recovers in seconds instead of locking out OIDC peers for 45–90 seconds.
const EMPTY_SNAPSHOT_TTL: Duration = Duration::from_secs(3);
const DNS_CACHE_TTL: Duration = Duration::from_secs(20);
const DNS_CACHE_MAX_ENTRIES: usize = 64;

fn snapshot_ttl_for(tunnels: &[MeshTunnel]) -> Duration {
    if tunnels.is_empty() {
        EMPTY_SNAPSHOT_TTL
    } else {
        SNAPSHOT_TTL
    }
}

struct MeshSnapshot {
    at: Instant,
    tunnels: Arc<Vec<MeshTunnel>>,
    refreshing: bool,
}

fn snapshot_cache() -> &'static Mutex<Option<MeshSnapshot>> {
    static C: OnceLock<Mutex<Option<MeshSnapshot>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

fn mesh_detect_gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

struct SnapshotRefreshGuard {
    committed: bool,
}

impl Drop for SnapshotRefreshGuard {
    fn drop(&mut self) {
        if !self.committed {
            if let Ok(mut guard) = snapshot_cache().lock() {
                if let Some(ref mut snap) = *guard {
                    snap.refreshing = false;
                }
            }
        }
    }
}

fn refresh_mesh_snapshot_sync() -> Arc<Vec<MeshTunnel>> {
    let _gate = mesh_detect_gate().lock().unwrap_or_else(|e| e.into_inner());
    let fresh = Arc::new(detect_tunnels_inner(true));
    if let Ok(mut guard) = snapshot_cache().lock() {
        *guard = Some(MeshSnapshot {
            at: Instant::now(),
            tunnels: fresh.clone(),
            refreshing: false,
        });
    }
    fresh
}

type DnsCacheMap = std::collections::HashMap<(String, u16), (Instant, Vec<SocketAddr>)>;

fn hostname_dns_cache() -> &'static Mutex<DnsCacheMap> {
    static CACHE: OnceLock<Mutex<DnsCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn cached_hostname_dns(host: &str, port: u16, now: Instant) -> Option<Vec<SocketAddr>> {
    let guard = hostname_dns_cache().lock().ok()?;
    let (at, addrs) = guard.get(&(host.to_string(), port))?;
    if now.saturating_duration_since(*at) < DNS_CACHE_TTL {
        Some(addrs.clone())
    } else {
        None
    }
}

fn cache_hostname_dns(host: String, port: u16, addrs: Vec<SocketAddr>, now: Instant) {
    if addrs.is_empty() {
        return;
    }
    if let Ok(mut guard) = hostname_dns_cache().lock() {
        guard.retain(|_, (at, _)| now.saturating_duration_since(*at) < DNS_CACHE_TTL);
        if guard.len() >= DNS_CACHE_MAX_ENTRIES && !guard.contains_key(&(host.clone(), port)) {
            guard.clear();
        }
        guard.insert((host, port), (now, addrs));
    }
}

/// Mesh tunnels connected on this machine (cached for 45 seconds when active, 3 seconds when
/// empty, single-flight on cold start, and non-blocking background refresh on stale hit).
pub fn connected_meshes() -> Arc<Vec<MeshTunnel>> {
    let cache = snapshot_cache();
    let mut spawn_bg = false;
    let cached_tunnels = if let Ok(mut guard) = cache.lock() {
        if let Some(ref mut snap) = *guard {
            let ttl = snapshot_ttl_for(&snap.tunnels);
            if snap.at.elapsed() < ttl {
                return snap.tunnels.clone();
            }
            if !snap.refreshing {
                snap.refreshing = true;
                spawn_bg = true;
            }
            Some(snap.tunnels.clone())
        } else {
            None
        }
    } else {
        None
    };

    if let Some(stale) = cached_tunnels {
        if spawn_bg {
            let job = || {
                let mut guard = SnapshotRefreshGuard { committed: false };
                let _ = refresh_mesh_snapshot_sync();
                guard.committed = true;
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(job);
            } else {
                let _ = std::thread::Builder::new()
                    .name("mdt-mesh-refresh".into())
                    .spawn(job);
            }
        }
        return stale;
    }

    // Cold start: single-flight serialize with double-check so concurrent callers share one probe.
    let _gate = mesh_detect_gate().lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(guard) = cache.lock() {
        if let Some(ref snap) = *guard {
            if snap.at.elapsed() < snapshot_ttl_for(&snap.tunnels) {
                return snap.tunnels.clone();
            }
        }
    }
    let fresh = Arc::new(detect_tunnels());
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(MeshSnapshot {
            at: Instant::now(),
            tunnels: fresh.clone(),
            refreshing: false,
        });
    }
    fresh
}

/// Drops the cached snapshot, verified DNS cache, and pooled pinned HTTP clients, e.g. after
/// waking from sleep or a network/VPN change so stale keepalive sockets and negative mesh entries
/// are never reused.
pub fn invalidate() {
    if let Ok(mut guard) = snapshot_cache().lock() {
        *guard = None;
    }
    if let Ok(mut guard) = hostname_dns_cache().lock() {
        guard.clear();
    }
    if let Ok(mut guard) = pinned_client_cache().lock() {
        guard.clear();
    }
}

/// Rate-limited on-demand mesh refresh used when `assess(url)` is about to fail closed on a
/// mesh-looking host (`100.64.0.0/10`, `*.ts.net`, `*.netbird.*`) while the cached tunnel list
/// is empty — recovers within ~2s of Tailscale coming back after sleep without blocking hot paths.
async fn maybe_refresh_empty_meshes_on_demand() -> Option<Arc<Vec<MeshTunnel>>> {
    let should_refresh = match snapshot_cache().lock() {
        Ok(guard) => match &*guard {
            Some(snap) => snap.tunnels.is_empty() && snap.at.elapsed() >= Duration::from_secs(2),
            None => true,
        },
        Err(_) => false,
    };
    if !should_refresh {
        return None;
    }
    tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(refresh_mesh_snapshot_sync),
    )
    .await
    .ok()
    .and_then(Result::ok)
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

/// Verify a set of DNS-resolved `SocketAddr`s against the active mesh tunnels and routing table.
///
/// Accepts IPv4-only mesh answers as well as Tailscale dual-stack MagicDNS answers where EVERY
/// IPv4 address is verified through an active mesh tunnel AND EVERY IPv6 address lies inside
/// Tailscale's CGNAT ULA range (`fd7a:115c:a1e0::/48`), returning ONLY the verified IPv4
/// `SocketAddr`s to pin in `PinnedResolver`. Fails closed on any non-mesh IPv4, any non-Tailscale
/// IPv6, or when no verified IPv4 address is present.
fn verify_resolved_mesh_addrs(
    addrs: &[SocketAddr],
    tunnels: &[MeshTunnel],
    egress: &dyn Fn(Ipv4Addr) -> Option<Ipv4Addr>,
) -> Option<(MeshProduct, Vec<SocketAddr>)> {
    if addrs.is_empty() {
        return None;
    }
    let mut product = None;
    let mut pinned_v4: Vec<SocketAddr> = Vec::new();
    for a in addrs {
        match a.ip() {
            IpAddr::V4(v4) => match mesh_route_for_ip(tunnels, v4, egress) {
                Some(m) => {
                    product = product.or(Some(m));
                    pinned_v4.push(*a);
                }
                None => return None,
            },
            IpAddr::V6(v6) => {
                if !in_tailscale_ula_v6(v6) {
                    return None;
                }
            }
        }
    }
    match product {
        Some(m) if !pinned_v4.is_empty() => Some((m, pinned_v4)),
        _ => None,
    }
}

/// Full assessment, resolving host names. A name is credential-safe only when **every** address
/// it resolves to is carried by a connected mesh (or Tailscale dual-stack ULA IPv6 alongside
/// verified IPv4 mesh addresses); only the verified IPv4 addresses are pinned for the connection.
pub async fn assess(url: &str) -> RouteAssessment {
    let mut tunnels = connected_meshes();
    let mut base = assess_sync_with(url, &tunnels, &egress_source);
    if base.credential_safe || base.kind == RouteKind::Invalid {
        return base;
    }
    let Some(p) = parse(url) else { return base };
    // If we are about to reject a mesh-looking URL while the cached tunnel snapshot is empty
    // (e.g. right after waking from sleep while Tailscale reconnected), run one rate-limited
    // synchronous tunnel refresh before failing closed.
    if tunnels.is_empty() && looks_like_mesh_host(&p.host) {
        if let Some(refreshed) = maybe_refresh_empty_meshes_on_demand().await {
            if !refreshed.is_empty() {
                tunnels = refreshed;
                base = assess_sync_with(url, &tunnels, &egress_source);
                if base.credential_safe || base.kind == RouteKind::Invalid {
                    return base;
                }
            }
        }
    }
    if p.host.parse::<IpAddr>().is_ok() {
        return base;
    }
    let now = Instant::now();
    if let Some(cached_addrs) = cached_hostname_dns(&p.host, p.port, now) {
        if let Some((m, pinned_v4)) = verify_resolved_mesh_addrs(&cached_addrs, &tunnels, &egress_source) {
            return assessment(url, RouteKind::Mesh, Some(m), true, Some((p.host, pinned_v4)));
        }
        return base;
    }
    let Ok(Ok(addrs)) =
        tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host((p.host.as_str(), p.port))).await
    else {
        return base;
    };
    let addrs: Vec<SocketAddr> = addrs.collect();
    match verify_resolved_mesh_addrs(&addrs, &tunnels, &egress_source) {
        Some((m, pinned_v4)) => {
            cache_hostname_dns(p.host.clone(), p.port, pinned_v4.clone(), Instant::now());
            assessment(url, RouteKind::Mesh, Some(m), true, Some((p.host, pinned_v4)))
        }
        None => base,
    }
}

/// Whether the desktop app's web view would refuse this URL: a plaintext (`http`/`ws`) load that
/// macOS App Transport Security doesn't allow under the app's `Info.plist`
/// (`NSAllowsLocalNetworking` plus exceptions for `ts.net`, `netbird.cloud`, `netbird.selfhosted`).
///
/// Measured in a `tauri://localhost` WKWebView with those keys:
/// - allowed: loopback, private LAN IPv4 (RFC 1918), link-local, single-label names (`labhost`),
///   `*.local`, and the excepted mesh domains (`labhost.tailabc123.ts.net`);
/// - blocked: every other IP literal, including Tailscale/NetBird `100.64.0.0/10` and IPv6 ULA
///   mesh addresses, and every other host name.
///
/// So among otherwise equal mesh routes the app must be handed the MagicDNS *name*, not the IP.
pub fn webview_blocks_plaintext(url: &str) -> bool {
    let Some(p) = parse(url) else { return false };
    if !matches!(p.scheme.as_str(), "http" | "ws") {
        return false;
    }
    let host = p.host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host == "localhost" {
        return false;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => !(v4.is_loopback() || v4.is_private() || v4.is_link_local()),
            IpAddr::V6(v6) => !(v6.is_loopback() || (v6.segments()[0] & 0xffc0) == 0xfe80),
        };
    }
    let host = host.trim_end_matches('.');
    let allowed_domain = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    !(!host.contains('.')
        || allowed_domain("local")
        || allowed_domain("ts.net")
        || allowed_domain("netbird.cloud")
        || allowed_domain("netbird.selfhosted"))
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
                .connect_timeout(Duration::from_secs(4))
                .pool_idle_timeout(Duration::from_secs(20))
                .tcp_keepalive(Duration::from_secs(15))
                .no_proxy()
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

/// Streaming (no total request timeout) HTTP client bound to a verified mesh route, for long-lived
/// SSE relays (`connect_timeout` only, `Policy::none()`, `no_proxy()`, pinned DNS).
pub(crate) fn pinned_streaming_client(
    transport: &CredentialTransport,
    connect_timeout: Duration,
) -> Option<reqwest::Client> {
    match transport {
        CredentialTransport::HttpsOrLoopback => None,
        CredentialTransport::PinnedMesh { host, addrs, .. } => reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(PinnedResolver {
                expected_host: host.clone(),
                pinned: addrs.clone(),
            }))
            .build()
            .ok(),
    }
}

// ---------------------------------------------------------------------------------------------
// HTTP API (for the app, so it never keeps its own copy of these rules)
// ---------------------------------------------------------------------------------------------

/// `GET /api/v1/network/status`: mesh VPNs connected on this machine.
pub async fn api_network_status() -> axum::Json<serde_json::Value> {
    let prev = snapshot_cache()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.tunnels.clone()))
        .unwrap_or_else(|| Arc::new(Vec::new()));
    invalidate();
    let meshes = match tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(connected_meshes),
    )
    .await
    {
        Ok(Ok(m)) => m,
        _ => prev,
    };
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
        InterfaceAddr {
            name: name.into(),
            address: Ipv4Addr::from(ip),
            prefix,
            up: true,
            has_tailscale_ula_v6: false,
        }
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
        // macOS: utun requires CGNAT or Tailscale ULA + active daemon corroboration.
        let mac_ts = classify_interface(&iface("utun4", [100, 101, 132, 27], 32), InstalledProducts { tailscale: true, ..NONE }).unwrap();
        assert_eq!(mac_ts.product, MeshProduct::Tailscale);
        let mac_nb = classify_interface(&iface("utun5", [100, 92, 4, 7], 32), InstalledProducts { netbird: true, ..NONE }).unwrap();
        assert_eq!(mac_nb.product, MeshProduct::Netbird);
        // Security (NET-R7-H1): arbitrary non-CGNAT utun VPN must NEVER be classified as WireGuard/Tailscale/NetBird
        assert!(classify_interface(&iface("utun6", [10, 8, 0, 2], 24), ALL).is_none());
        // Uncorroborated CGNAT-only utun without Tailscale ULA must still return None when no daemon is running
        assert!(classify_interface(&iface("utun8", [100, 101, 132, 27], 32), NONE).is_none());
        // macOS Standalone Tailscale System Extension: CGNAT + Tailscale ULA (`fd7a:115c:a1e0::/48`)
        // on the same UP utun* is self-corroborating even if process matching returns false.
        let mut mac_ts_standalone = iface("utun9", [100, 101, 132, 27], 32);
        mac_ts_standalone.has_tailscale_ula_v6 = true;
        let ts_standalone = classify_interface(&mac_ts_standalone, NONE).unwrap();
        assert_eq!(ts_standalone.product, MeshProduct::Tailscale);
        let mut mac_ts_ula = iface("utun7", [10, 8, 0, 2], 24);
        mac_ts_ula.has_tailscale_ula_v6 = true;
        let ts_ula = classify_interface(&mac_ts_ula, InstalledProducts { tailscale: true, ..NONE }).unwrap();
        assert_eq!(ts_ula.product, MeshProduct::Tailscale);
        let mac_zt = classify_interface(&iface("feth1234", [10, 147, 17, 5], 24), InstalledProducts { zerotier: true, ..NONE }).unwrap();
        assert_eq!(mac_zt.product, MeshProduct::Zerotier);
    }

    #[test]
    fn every_macos_tailscale_app_counts_as_a_running_tailscale() {
        for name in [
            "tailscaled",
            "io.tailscale.ipn.macsys.network-extension",
            "io.tailscale.ipn.macos.network-extension",
            "IPNExtension",
        ] {
            assert!(MACOS_TAILSCALE_PROCESSES.contains(&name), "{name} is not recognised");
        }
        // Names > 15 chars MUST use `-f` (full argv) on macOS because Darwin `p_comm` truncates
        // at 15 bytes (`MAXCOMLEN - 1`), making `pgrep -x` fail for System/Network Extensions.
        assert_eq!(macos_pgrep_flag_and_pattern("tailscaled"), ("-x", "tailscaled".into()));
        assert_eq!(macos_pgrep_flag_and_pattern("IPNExtension"), ("-x", "IPNExtension".into()));
        let (flag, pat) = macos_pgrep_flag_and_pattern("io.tailscale.ipn.macsys.network-extension");
        assert_eq!(flag, "-f");
        assert_eq!(pat, r"(^|/)io\.tailscale\.ipn\.macsys\.network-extension($| )");
        let (flag2, pat2) = macos_pgrep_flag_and_pattern("io.tailscale.ipn.macos.network-extension");
        assert_eq!(flag2, "-f");
        assert_eq!(pat2, r"(^|/)io\.tailscale\.ipn\.macos\.network-extension($| )");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_that_is_not_running_is_not_reported() {
        assert!(!is_macos_daemon_running("metrodeck-no-such-process-for-test"));
    }

    #[test]
    fn looks_like_mesh_host_rejects_netbird_substring_spoofing() {
        assert!(looks_like_mesh_host("homelab.tail1234.ts.net"));
        assert!(looks_like_mesh_host("node.netbird.cloud"));
        assert!(looks_like_mesh_host("node.netbird.selfhosted"));
        assert!(looks_like_mesh_host("100.86.10.5"));
        // NET-R7-C1: substring `.netbird.` in attacker-controlled domain must NOT match
        assert!(!looks_like_mesh_host("evil.netbird.attacker.com"));
        assert!(!looks_like_mesh_host("a.netbird.evil.org"));
        assert!(!looks_like_mesh_host("100.100.100.200"));
    }

    #[test]
    fn cli_reported_tunnels_rejects_unverified_cgnat_fallback() {
        let fallback_ts = crate::infra_registry::TailscaleSummary {
            installed: true,
            active: true,
            dns_name: None,
            ip: Some("100.86.10.5".into()),
            cli_verified: false,
        };
        let empty_nb = crate::infra_registry::NetbirdSummary::default();
        assert!(
            cli_reported_tunnels_from(&fallback_ts, &empty_nb).is_empty(),
            "CGNAT fallback without CLI BackendState==Running must NOT become a trusted Tailscale tunnel"
        );

        let verified_ts = crate::infra_registry::TailscaleSummary {
            installed: true,
            active: true,
            dns_name: Some("node.tail123.ts.net".into()),
            ip: Some("100.86.10.5".into()),
            cli_verified: true,
        };
        let tunnels = cli_reported_tunnels_from(&verified_ts, &empty_nb);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].product, MeshProduct::Tailscale);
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
        // Measured in a tauri:// WKWebView with the app's ATS keys.
        assert!(webview_blocks_plaintext("http://100.86.10.5:8420"));
        assert!(webview_blocks_plaintext("ws://100.86.10.5:8420"));
        assert!(webview_blocks_plaintext("http://[fd7a:115c:a1e0::1]:8420"));
        assert!(webview_blocks_plaintext("http://1.1.1.1/"));
        assert!(webview_blocks_plaintext("ws://homelab.example.com:8420"));
        assert!(!webview_blocks_plaintext("http://labhost.tailabc123.ts.net:8420"));
        assert!(!webview_blocks_plaintext("ws://labhost.tailabc123.ts.net:8420"));
        assert!(!webview_blocks_plaintext("http://node.netbird.cloud:8420"));
        assert!(!webview_blocks_plaintext("http://192.168.77.95:8420"));
        assert!(!webview_blocks_plaintext("http://labhost:8420"));
        assert!(!webview_blocks_plaintext("http://labhost.local:8420"));
        assert!(!webview_blocks_plaintext("http://127.0.0.1:8420"));
        assert!(!webview_blocks_plaintext("http://localhost:8420"));
        assert!(!webview_blocks_plaintext("https://100.86.10.5"));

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
        // The web view can open the MagicDNS name (ts.net exception) but not the mesh IP.
        assert_eq!(v[0].url, "http://labhost.tail.ts.net:8420");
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

    #[test]
    fn tailscale_dual_stack_magicdns_accepts_ula_v6_and_pins_only_v4() {
        let t = tunnels();
        let v4: SocketAddr = "100.86.10.5:8420".parse().unwrap();
        let ts_v6: SocketAddr = "[fd7a:115c:a1e0::1a2b:3c4d]:8420".parse().unwrap();

        // Dual-stack Tailscale MagicDNS (IPv4 + Tailscale ULA IPv6) succeeds and pins ONLY IPv4.
        let (product, pinned) = verify_resolved_mesh_addrs(&[v4, ts_v6], &t, &routes)
            .expect("dual-stack Tailscale MagicDNS must be accepted");
        assert_eq!(product, MeshProduct::Tailscale);
        assert_eq!(pinned, vec![v4], "must pin only verified IPv4 addresses");

        // Any non-Tailscale IPv6 (public, LAN ULA, link-local) must fail closed!
        let public_v6: SocketAddr = "[2001:db8::1]:8420".parse().unwrap();
        assert!(verify_resolved_mesh_addrs(&[v4, public_v6], &t, &routes).is_none());
        let other_ula: SocketAddr = "[fd00::1]:8420".parse().unwrap();
        assert!(verify_resolved_mesh_addrs(&[v4, other_ula], &t, &routes).is_none());

        // Any non-mesh IPv4 mixed in must fail closed!
        let lan_v4: SocketAddr = "192.168.1.50:8420".parse().unwrap();
        assert!(verify_resolved_mesh_addrs(&[v4, lan_v4, ts_v6], &t, &routes).is_none());

        // IPv6-only with zero verified IPv4 addresses must fail closed!
        assert!(verify_resolved_mesh_addrs(&[ts_v6], &t, &routes).is_none());
    }

    #[test]
    fn hostname_dns_cache_hits_expires_and_invalidates() {
        let host = format!("node-{}.tail.ts.net", uuid::Uuid::now_v7().simple());
        let v4: SocketAddr = "100.86.10.9:8420".parse().unwrap();
        let t0 = Instant::now();

        assert!(cached_hostname_dns(&host, 8420, t0).is_none());
        cache_hostname_dns(host.clone(), 8420, vec![v4], t0);

        // Hit within 20s TTL
        assert_eq!(
            cached_hostname_dns(&host, 8420, t0 + Duration::from_secs(5)),
            Some(vec![v4])
        );
        // Miss after 20s TTL
        assert!(cached_hostname_dns(&host, 8420, t0 + DNS_CACHE_TTL + Duration::from_secs(1)).is_none());

        // Invalidate drops cached DNS entries immediately
        invalidate();
        assert!(cached_hostname_dns(&host, 8420, t0 + Duration::from_secs(1)).is_none());
    }
}
