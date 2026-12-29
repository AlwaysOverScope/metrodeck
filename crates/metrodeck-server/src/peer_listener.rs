//! Hot-startable, authenticated non-loopback peer listener for Desktop Local Hosting.
//!
//! Desktop Tauri apps start `metrodeck-daemon` bound to `127.0.0.1:8420` so local loopback UI
//! requests work without manual setup. When the user signs into a MetroDeck account (OIDC) or
//! enables Local Hosting / Machine Availability, this manager dynamically binds secondary TCP
//! listeners on the machine's non-loopback Tailscale, NetBird, and private LAN interface IPs
//! (without restarting the daemon or disturbing `127.0.0.1:8420`).
//!
//! Security invariants:
//! - Never binds any non-loopback socket when `local_cfg.enabled == false` or
//!   `local_cfg.auth_mode == InfraAuthMode::Disabled`.
//! - Every accepted peer connection carries its real non-loopback `ConnectInfo<SocketAddr>`,
//!   which `daemon_auth_middleware` strictly authenticates against `local_cfg.auth_mode`
//!   (OIDC JWT + account allowlist or Pairing Token), failing closed on every request.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

use axum::Router;
use metrodeck_protocol::InfraAuthMode;
use tokio::task::JoinHandle;

use crate::state::AppState;

struct ActivePeerTask {
    handle: JoinHandle<()>,
    url: String,
}

#[derive(Default)]
struct PeerListenerInner {
    router: Option<Router>,
    tls_enabled: bool,
    tasks: HashMap<SocketAddr, ActivePeerTask>,
}

#[derive(Default)]
pub struct PeerListenerManager {
    inner: Mutex<PeerListenerInner>,
}

fn is_loopback_bind_addr(bind_addr: &str) -> bool {
    let trimmed = bind_addr.trim();
    let host = trimmed
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .or_else(|| trimmed.rsplit_once(':').map(|(h, _)| h))
        .unwrap_or(trimmed)
        .trim();
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn extract_bind_port(bind_addr: &str) -> u16 {
    bind_addr
        .trim()
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(8420)
}

fn format_url_for_addr(addr: SocketAddr, tls_enabled: bool) -> String {
    let scheme = if tls_enabled { "https" } else { "http" };
    match addr {
        SocketAddr::V4(v4) => format!("{scheme}://{}:{}", v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!("{scheme}://[{}]:{}", v6.ip(), v6.port()),
    }
}

fn filter_bindable_peer_addrs(urls: &[String], port: u16) -> BTreeSet<SocketAddr> {
    let mut addrs = BTreeSet::new();
    for raw_url in urls {
        let Ok(parsed) = reqwest::Url::parse(raw_url.trim()) else {
            continue;
        };
        let Some(host) = parsed.host_str() else {
            continue;
        };
        let clean = host.trim_start_matches('[').trim_end_matches(']');
        let Ok(ip) = clean.parse::<IpAddr>() else {
            // Hostname (e.g. Tailscale MagicDNS *.ts.net) — covered by binding the Tailscale IP.
            continue;
        };
        // Security (NET-R7-M4): Plain-HTTP peer listeners may ONLY bind private RFC1918,
        // CGNAT (100.64.0.0/10), or IPv6 ULA interfaces — NEVER public routable IPs,
        // loopback, unspecified, link-local, or cloud metadata addresses.
        if !crate::net_security::is_private_or_loopback_ip(ip)
            || ip.is_loopback()
            || ip.is_unspecified()
            || crate::net_security::is_metadata_or_special_ip(ip)
        {
            continue;
        }
        addrs.insert(SocketAddr::new(ip, port));
    }
    addrs
}

fn extract_bindable_peer_addrs(state: &AppState, port: u16) -> BTreeSet<SocketAddr> {
    let local_cfg = crate::infra_registry::get_local_infra_config(state);
    let tls_enabled =
        state.config.tls_cert_path.is_some() && state.config.tls_key_path.is_some();
    let bind_hint = format!("0.0.0.0:{port}");
    let endpoints = crate::infra_registry::detect_local_endpoints_with_tls(
        &bind_hint,
        local_cfg.public_url.as_deref(),
        tls_enabled,
    );
    let urls: Vec<String> = endpoints.into_iter().map(|ep| ep.url).collect();
    filter_bindable_peer_addrs(&urls, port)
}

impl PeerListenerManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach the built Axum router once during daemon startup so runtime hosting toggles can
    /// dynamically open/close authenticated peer listeners without restarting the daemon.
    pub fn attach_router(&self, router: Router, tls_enabled: bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.router = Some(router);
        guard.tls_enabled = tls_enabled;
    }

    /// Return the non-loopback `http(s)://<ip>:<port>` URLs currently bound and listening.
    pub fn active_urls(&self) -> Vec<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.tasks.retain(|_, task| !task.handle.is_finished());
        let mut urls: Vec<String> = guard.tasks.values().map(|t| t.url.clone()).collect();
        urls.sort();
        urls
    }

    pub fn is_active(&self) -> bool {
        !self.active_urls().is_empty()
    }

    /// Stop all active peer listeners (e.g. when Local Hosting is turned off or Kill Switch engaged).
    pub fn stop_all(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (_, task) in guard.tasks.drain() {
            task.handle.abort();
        }
    }

    /// Synchronize active non-loopback peer listeners with the current `LocalHostInfraConfig`.
    /// Safe to call from both async handlers and background watchers; no-op if no router is attached
    /// or if the main daemon is already bound non-loopback.
    pub fn reconcile(&self, state: &AppState) {
        // If main listener is already bound non-loopback (e.g. Homelab 0.0.0.0:8420), nothing extra needed.
        if !is_loopback_bind_addr(&state.config.bind_addr) {
            self.stop_all();
            return;
        }

        let local_cfg = crate::infra_registry::get_local_infra_config(state);
        // Fail closed: never expose a peer listener unless hosting is enabled AND auth is non-disabled.
        if !local_cfg.enabled || local_cfg.auth_mode == InfraAuthMode::Disabled {
            self.stop_all();
            return;
        }

        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let port = extract_bind_port(&state.config.bind_addr);
        let desired = extract_bindable_peer_addrs(state, port);

        let (router, tls_enabled, to_spawn) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(router) = guard.router.clone() else {
                return;
            };
            let tls_enabled = guard.tls_enabled;

            // Prune finished or no-longer-desired listeners
            let stale: Vec<SocketAddr> = guard
                .tasks
                .iter()
                .filter(|(addr, task)| task.handle.is_finished() || !desired.contains(addr))
                .map(|(addr, _)| *addr)
                .collect();
            for addr in stale {
                if let Some(old) = guard.tasks.remove(&addr) {
                    old.handle.abort();
                }
            }

            let missing: Vec<SocketAddr> = desired
                .into_iter()
                .filter(|addr| !guard.tasks.contains_key(addr))
                .collect();
            (router, tls_enabled, missing)
        };

        if to_spawn.is_empty() {
            return;
        }

        // TLS hot-peer listeners are only spawned for plain HTTP sockets when TLS isn't configured;
        // if native PQ TLS is configured on a loopback-only daemon, skip plain-HTTP peer binds.
        if tls_enabled {
            return;
        }

        let mut bound_any = false;
        for addr in to_spawn {
            // Bind synchronously via std::net::TcpListener first so we know immediately whether
            // the interface IP is bindable and can populate `active_urls()` right away!
            let std_listener = match std::net::TcpListener::bind(addr) {
                Ok(l) => {
                    if l.set_nonblocking(true).is_err() {
                        continue;
                    }
                    l
                }
                Err(err) => {
                    tracing::debug!(addr = %addr, error = %err, "Skipping non-bindable peer listener address");
                    continue;
                }
            };
            bound_any = true;
            let url = format_url_for_addr(addr, false);
            let app = router.clone();
            let handle = rt.spawn(async move {
                let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else {
                    return;
                };
                tracing::info!(
                    addr = %addr,
                    "metrodeck authenticated desktop peer listener active"
                );
                if let Err(err) = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                {
                    tracing::debug!(addr = %addr, error = %err, "peer listener stopped");
                }
            });
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.tasks.insert(addr, ActivePeerTask { handle, url }) {
                prev.handle.abort();
            }
        }
        // When a new non-loopback interface (e.g. Tailscale after sleep/wake) becomes bindable,
        // invalidate cached mesh/peer routes so OIDC federation reconnects immediately.
        if bound_any {
            crate::net_routes::invalidate();
            crate::peer_federation::invalidate_peer_cache();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_bindable_peer_addrs_rejects_public_loopback_and_metadata_ips() {
        let urls = vec![
            "http://203.0.113.42:8420".to_string(),
            "http://8.8.8.8:8420".to_string(),
            "http://[2001:4860:4860::8888]:8420".to_string(),
            "http://127.0.0.1:8420".to_string(),
            "http://[::1]:8420".to_string(),
            "http://0.0.0.0:8420".to_string(),
            "http://169.254.169.254:8420".to_string(),
            "http://100.100.100.200:8420".to_string(),
            "http://192.168.1.50:8420".to_string(),
            "http://10.0.0.12:8420".to_string(),
            "http://100.86.10.5:8420".to_string(),
            "http://[fd7a:115c:a1e0::1]:8420".to_string(),
            "http://my-pc.tail1234.ts.net:8420".to_string(),
        ];
        let addrs = filter_bindable_peer_addrs(&urls, 8420);
        let ips: Vec<String> = addrs.iter().map(|a| a.ip().to_string()).collect();
        assert!(ips.contains(&"192.168.1.50".to_string()));
        assert!(ips.contains(&"10.0.0.12".to_string()));
        assert!(ips.contains(&"100.86.10.5".to_string()));
        assert!(ips.contains(&"fd7a:115c:a1e0::1".to_string()));
        assert_eq!(addrs.len(), 4, "must reject all public, loopback, and metadata IPs: {ips:?}");
    }
}
