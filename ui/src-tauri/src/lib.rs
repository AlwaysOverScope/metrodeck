mod bitwarden_sm;
mod daemon_supervisor;
mod embedded_core;
mod desktop_export;
mod desktop_notify;
mod desktop_oauth;
mod desktop_updater;
#[cfg(target_os = "macos")]
mod macos_updater;
mod native_ssh;
mod pqc_tls;
mod private_http;
#[cfg(desktop)]
mod tray;
#[cfg(desktop)]
mod window_state;

use serde::Serialize;
#[cfg(not(mobile))]
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
#[cfg(not(mobile))]
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub family: String,
    pub app_version: String,
    pub runtime: String,
    pub is_mobile: bool,
    pub pqc_tls_active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonProbeResult {
    pub reachable: bool,
    pub address: String,
    pub latency_ms: u128,
    pub detail: String,
}

#[tauri::command]
fn get_platform_info() -> PlatformInfo {
    let is_mobile = cfg!(any(target_os = "android", target_os = "ios"));
    PlatformInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        family: std::env::consts::FAMILY.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        runtime: if is_mobile {
            "tauri-mobile".to_string()
        } else {
            "tauri-desktop".to_string()
        },
        is_mobile,
        pqc_tls_active: pqc_tls::is_pqc_rustls_provider_active(),
    }
}

#[cfg(not(mobile))]
fn normalize_loopback_host(host: Option<String>) -> Result<String, String> {
    let raw = host.unwrap_or_else(|| "127.0.0.1".to_string());
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        Ok("localhost".to_string())
    } else if trimmed == "127.0.0.1" {
        Ok("127.0.0.1".to_string())
    } else if trimmed == "::1" || trimmed == "[::1]" {
        Ok("[::1]".to_string())
    } else {
        Err(format!(
            "Refusing to probe non-loopback host '{trimmed}' (only 127.0.0.1, localhost, or ::1 are permitted)"
        ))
    }
}

#[cfg(not(mobile))]
fn sort_loopback_addrs_ipv4_first(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut loopback: Vec<SocketAddr> = addrs.into_iter().filter(|a| a.ip().is_loopback()).collect();
    loopback.sort_by_key(|a| !a.is_ipv4());
    loopback
}

#[cfg(not(mobile))]
fn probe_loopback_addrs_tcp(addrs: &[SocketAddr], per_addr_timeout: Duration) -> Result<(), String> {
    if addrs.is_empty() {
        return Err("Could not resolve loopback daemon host address".to_string());
    }
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(addr, per_addr_timeout) {
            Ok(_) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }
    Err(match last_err {
        Some(err) => format!("Connection refused or timed out: {err}"),
        None => "Could not resolve loopback daemon host address".to_string(),
    })
}

#[tauri::command]
async fn check_local_daemon(host: Option<String>, port: Option<u16>) -> DaemonProbeResult {
    #[cfg(mobile)]
    {
        let _ = (host, port);
        return DaemonProbeResult {
            reachable: false,
            address: String::new(),
            latency_ms: 0,
            detail: "Local daemon probing is disabled on mobile".to_string(),
        };
    }

    #[cfg(not(mobile))]
    {
        let port_num = port.unwrap_or(8420);
        let host_str = match normalize_loopback_host(host) {
            Ok(h) => h,
            Err(detail) => {
                return DaemonProbeResult {
                    reachable: false,
                    address: String::new(),
                    latency_ms: 0,
                    detail,
                };
            }
        };
        let target = format!("{host_str}:{port_num}");
        let start = Instant::now();

        let target_clone = target.clone();
        let probe = tokio::task::spawn_blocking(move || {
            let resolved = target_clone
                .to_socket_addrs()
                .map(sort_loopback_addrs_ipv4_first)
                .unwrap_or_default();
            probe_loopback_addrs_tcp(&resolved, Duration::from_millis(150))
        })
        .await;

        match probe {
            Ok(Ok(())) => DaemonProbeResult {
                reachable: true,
                address: target,
                latency_ms: start.elapsed().as_millis(),
                detail: "TCP listener reachable on MetroDeck daemon port".to_string(),
            },
            Ok(Err(detail)) => DaemonProbeResult {
                reachable: false,
                address: target,
                latency_ms: start.elapsed().as_millis(),
                detail,
            },
            Err(err) => DaemonProbeResult {
                reachable: false,
                address: target,
                latency_ms: start.elapsed().as_millis(),
                detail: format!("Daemon probe task failed: {err}"),
            },
        }
    }
}

#[tauri::command]
fn prepare_relaunch_skip_daemon_shutdown() {
    daemon_supervisor::set_skip_daemon_shutdown_on_exit(true);
}

#[tauri::command]
fn restart_desktop_app(app: tauri::AppHandle) {
    daemon_supervisor::set_skip_daemon_shutdown_on_exit(true);
    app.restart();
}

/// Restricts main WebView top-level navigations strictly to the trusted local app origin
/// (`tauri://localhost`, `http(s)://tauri.localhost` with default port; plus loopback
/// `localhost` / `127.0.0.1` ONLY in debug builds for the Vite dev server) so clicked links or
/// Mermaid `click` directives can never hijack the Tauri WebView to an external or arbitrary
/// local-service origin in release builds.
fn is_allowed_webview_navigation_with_dev_loopback(
    url: &tauri::Url,
    allow_dev_loopback: bool,
) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    match url.scheme() {
        "tauri" => host_lower == "localhost" && url.port().is_none(),
        "http" | "https" => match host_lower.as_str() {
            "tauri.localhost" => url.port().is_none(),
            "localhost" | "127.0.0.1" => allow_dev_loopback,
            _ => false,
        },
        _ => false,
    }
}

fn is_allowed_webview_navigation(url: &tauri::Url) -> bool {
    #[cfg(debug_assertions)]
    let allow_dev_loopback = true;
    #[cfg(not(debug_assertions))]
    let allow_dev_loopback = false;
    is_allowed_webview_navigation_with_dev_loopback(url, allow_dev_loopback)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Enable pure-Rust hybrid Post-Quantum TLS 1.3 (`X25519MLKEM768`) before any reqwest/TLS client starts.
    let _ = pqc_tls::install_pqc_rustls_provider();

    tauri::Builder::default()
        .plugin(
            tauri::plugin::Builder::<_, ()>::new("metrodeck-nav-guard")
                .on_navigation(|_webview, url| is_allowed_webview_navigation(url))
                .build(),
        )
        .setup(|_app| {
            #[cfg(mobile)]
            {
                use tauri::Manager;
                match _app.path().app_data_dir() {
                    Ok(data_dir) => embedded_core::spawn_startup_embedded_core(data_dir),
                    Err(err) => {
                        eprintln!(
                            "metrodeck: refusing to start embedded core without private app_data_dir: {err}"
                        );
                    }
                }
            }
            #[cfg(not(mobile))]
            daemon_supervisor::spawn_startup_auto_ensure();
            #[cfg(desktop)]
            {
                window_state::init(_app.handle());
                tray::init(_app.handle())?;
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(desktop)]
            match event {
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
                    desktop_export::cancel_active_export_dialog();
                }
                tauri::WindowEvent::Focused(true) => {
                    desktop_export::focus_active_export_dialog_window(window);
                }
                _ => {}
            }
            #[cfg(not(desktop))]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            get_platform_info,
            check_local_daemon,
            prepare_relaunch_skip_daemon_shutdown,
            restart_desktop_app,
            desktop_updater::check_desktop_app_update,
            desktop_updater::apply_desktop_app_update,
            daemon_supervisor::get_daemon_supervisor_status,
            daemon_supervisor::set_daemon_backend,
            daemon_supervisor::ensure_local_daemon,
            daemon_supervisor::restart_local_daemon,
            daemon_supervisor::check_daemon_update,
            daemon_supervisor::install_local_daemon,
            daemon_supervisor::set_daemon_host_mode,
            daemon_supervisor::stop_local_daemon,
            daemon_supervisor::open_daemon_logs,
            embedded_core::get_embedded_core_status,
            embedded_core::ensure_embedded_core,
            embedded_core::set_embedded_core_auth_token,
            desktop_oauth::open_external_url,
            desktop_oauth::open_editor_uri,
            desktop_notify::send_desktop_notification,
            desktop_export::save_exported_file,
            desktop_export::focus_active_export_dialog,
            desktop_export::reveal_exported_file,
            desktop_oauth::desktop_oauth_loopback_start,
            desktop_oauth::cli_oauth_loopback_relay_listen,
            desktop_oauth::cli_oauth_loopback_relay_cancel,
            bitwarden_sm::bws_native_status,
            bitwarden_sm::bws_native_configure,
            bitwarden_sm::bws_native_list_secrets,
            bitwarden_sm::bws_native_list_projects,
            bitwarden_sm::bws_native_create_secret,
            bitwarden_sm::bws_native_delete_secret,
            bitwarden_sm::bws_native_test_ref,
            bitwarden_sm::bws_native_disconnect,
            native_ssh::ssh_native_open,
            native_ssh::ssh_native_write,
            native_ssh::ssh_native_resize,
            native_ssh::ssh_native_close,
            native_ssh::ssh_native_list,
            native_ssh::ssh_native_scrollback,
            private_http::mobile_private_http_fetch,
        ])
        .build(tauri::generate_context!())
        .expect("error while building MetroDeck Tauri application")
        .run(|_app, event| {
            // Quitting MetroDeck (window close, Cmd+Q, tray Quit) stops the Core daemon the
            // app started, unless the user turned on Host mode.
            if let tauri::RunEvent::Exit = event {
                #[cfg(not(mobile))]
                desktop_export::cancel_active_export_dialog();
                #[cfg(desktop)]
                window_state::flush_on_exit(_app);
                daemon_supervisor::shutdown_on_app_exit();
            }
        });
}

#[cfg(test)]
mod tests {
    #[test]
    fn tauri_conf_disables_webview2_local_network_access_blocking() {
        let raw = include_str!("../tauri.conf.json");
        let cfg: serde_json::Value =
            serde_json::from_str(raw).expect("tauri.conf.json must be valid JSON");
        let args = cfg["app"]["windows"][0]["additionalBrowserArgs"]
            .as_str()
            .expect("main window must configure additionalBrowserArgs for WebView2 LNA");
        for required in [
            "--autoplay-policy=no-user-gesture-required",
            "msWebOOUI",
            "msPdfOOUI",
            "LocalNetworkAccessChecks",
            "LocalNetworkAccessChecksWebSockets",
            "BlockInsecurePrivateNetworkRequests",
            "PrivateNetworkAccessRespectPreflightResults",
            "msWebViewAllowLocalNetworkAccessChecks",
        ] {
            assert!(
                args.contains(required),
                "additionalBrowserArgs missing required flag `{required}`: {args}"
            );
        }
        assert!(
            !args.contains("msSmartScreenProtection"),
            "additionalBrowserArgs must not disable msSmartScreenProtection: {args}"
        );
    }

    #[cfg(not(mobile))]
    #[test]
    fn check_local_daemon_restricts_host_to_loopback() {
        use super::normalize_loopback_host;
        assert_eq!(normalize_loopback_host(None).unwrap(), "127.0.0.1");
        assert_eq!(normalize_loopback_host(Some("127.0.0.1".into())).unwrap(), "127.0.0.1");
        assert_eq!(normalize_loopback_host(Some("localhost".into())).unwrap(), "localhost");
        assert_eq!(normalize_loopback_host(Some("LOCALHOST".into())).unwrap(), "localhost");
        assert_eq!(normalize_loopback_host(Some("::1".into())).unwrap(), "[::1]");
        assert_eq!(normalize_loopback_host(Some("[::1]".into())).unwrap(), "[::1]");
        assert!(normalize_loopback_host(Some("192.168.1.1".into())).is_err());
        assert!(normalize_loopback_host(Some("169.254.169.254".into())).is_err());
        assert!(normalize_loopback_host(Some("example.com".into())).is_err());
        assert!(normalize_loopback_host(Some("0.0.0.0".into())).is_err());
    }

    #[cfg(not(mobile))]
    #[test]
    fn check_local_daemon_sorts_ipv4_first_and_falls_back_across_loopback_addrs() {
        use super::{probe_loopback_addrs_tcp, sort_loopback_addrs_ipv4_first};
        use std::net::{SocketAddr, TcpListener};
        use std::time::Duration;

        let v6: SocketAddr = "[::1]:8420".parse().unwrap();
        let v4: SocketAddr = "127.0.0.1:8420".parse().unwrap();
        let non_loopback: SocketAddr = "192.168.1.50:8420".parse().unwrap();
        let sorted = sort_loopback_addrs_ipv4_first([v6, non_loopback, v4]);
        assert_eq!(sorted, vec![v4, v6]);

        // Closed port followed by a live IPv4 listener must succeed via multi-addr fallback
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let dead_addr: SocketAddr = format!("127.0.0.1:{dead_port}").parse().unwrap();
        let live_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = live_listener.local_addr().unwrap();

        assert!(
            probe_loopback_addrs_tcp(&[dead_addr, live_addr], Duration::from_millis(150)).is_ok(),
            "probe_loopback_addrs_tcp must try subsequent resolved addresses"
        );
        assert!(probe_loopback_addrs_tcp(&[], Duration::from_millis(150)).is_err());
    }

    #[test]
    fn tauri_conf_starts_main_window_hidden_for_flicker_free_restore() {
        let raw = include_str!("../tauri.conf.json");
        let cfg: serde_json::Value =
            serde_json::from_str(raw).expect("tauri.conf.json must be valid JSON");
        assert_eq!(
            cfg["app"]["windows"][0]["visible"],
            serde_json::Value::Bool(false),
            "main window should start hidden so window_state::init can restore bounds before showing"
        );
    }

    #[test]
    fn webview_navigation_guard_restricts_to_trusted_app_origins() {
        use super::{
            is_allowed_webview_navigation, is_allowed_webview_navigation_with_dev_loopback,
        };
        for ok in [
            "tauri://localhost/index.html",
            "https://tauri.localhost/work",
            "http://tauri.localhost/settings",
        ] {
            let u = tauri::Url::parse(ok).unwrap();
            assert!(is_allowed_webview_navigation(&u), "should allow {ok}");
            assert!(
                is_allowed_webview_navigation_with_dev_loopback(&u, false),
                "release build should allow {ok}"
            );
        }
        // Loopback Vite dev origins are permitted ONLY in debug builds, never in release builds
        for dev_origin in ["http://localhost:1420/", "http://127.0.0.1:1420/work"] {
            let u = tauri::Url::parse(dev_origin).unwrap();
            assert!(
                is_allowed_webview_navigation_with_dev_loopback(&u, true),
                "debug build should allow {dev_origin}"
            );
            assert!(
                !is_allowed_webview_navigation_with_dev_loopback(&u, false),
                "release build must block {dev_origin}"
            );
            assert_eq!(
                is_allowed_webview_navigation(&u),
                cfg!(debug_assertions),
                "cfg!(debug_assertions) mismatch for {dev_origin}"
            );
        }
        for bad in [
            "https://evil.example.com/phish",
            "http://evil.example.com/",
            "https://tauri.localhost:8443/evil",
            "http://tauri.localhost:8080/evil",
            "tauri://localhost:9999/evil",
            "https://tauri.localhost.evil.com/",
            "https://user:pass@tauri.localhost/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
        ] {
            let u = tauri::Url::parse(bad).unwrap();
            assert!(!is_allowed_webview_navigation(&u), "should block {bad}");
        }
    }
}
