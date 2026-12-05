//! Native Desktop Loopback OAuth2 + PKCE Callback Listener (`127.0.0.1:<ephemeral>`).
//!
//! Enables zero-chicken-and-egg Google/GitHub/GitLab sign-in on Windows, macOS, and Linux
//! desktop apps even when connecting to an OIDC-protected remote daemon (e.g., homelab)
//! whose own `/api/v1/*` routes require a valid Bearer JWT before accepting requests.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DesktopOAuthCallbackResult {
    pub callback_url: String,
    pub redirect_uri: String,
}

#[cfg(not(mobile))]
mod desktop {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[cfg(target_os = "windows")]
    use std::os::windows::process::CommandExt;

    #[cfg(target_os = "windows")]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn percent_encode(input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 16);
        for b in input.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char);
                }
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    pub fn open_browser(url: &str) -> Result<(), String> {
        let trimmed = url.trim();
        if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return Err("Refusing to open non-HTTP(S) URL in system browser".to_string());
        }

        #[cfg(target_os = "windows")]
        {
            // Use rundll32 url.dll,FileProtocolHandler so query params with `&` are never
            // misinterpreted as cmd.exe command separators!
            let mut cmd = Command::new("rundll32.exe");
            cmd.args(["url.dll,FileProtocolHandler", trimmed])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            cmd.spawn()
                .map_err(|e| format!("Failed to open browser on Windows: {e}"))?;
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(trimmed)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to open browser on macOS: {e}"))?;
            return Ok(());
        }

        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(trimmed)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to open browser via xdg-open: {e}"))?;
            return Ok(());
        }
    }

    pub fn run_loopback_oauth(
        auth_url_template: String,
    ) -> Result<DesktopOAuthCallbackResult, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to bind local OAuth callback port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to inspect local OAuth port: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set nonblocking OAuth listener: {e}"))?;

        let redirect_uri = format!("http://127.0.0.1:{port}/api/v1/account/oauth/callback");
        let encoded_redirect = percent_encode(&redirect_uri);
        let auth_url = auth_url_template
            .replace("%7BREDIRECT_URI%7D", &encoded_redirect)
            .replace("{REDIRECT_URI}", &encoded_redirect);

        open_browser(&auth_url)?;

        let deadline = Instant::now() + Duration::from_secs(180);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path_and_query = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");

                    if !path_and_query.starts_with("/api/v1/account/oauth/callback") {
                        let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }

                    let html = concat!(
                        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Signed in to MetroDeck</title></head>",
                        "<body style=\"margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;",
                        "font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;background:#0b0d12;color:#e5e7eb\">",
                        "<div style=\"max-width:420px;padding:30px;border-radius:16px;background:#131720;border:1px solid #262c3a;text-align:center\">",
                        "<h2 style=\"margin:0 0 8px;font-size:18px;color:#34d399\">Signed in to MetroDeck</h2>",
                        "<p style=\"margin:0;color:#9ca3af;font-size:13.5px;line-height:1.5\">",
                        "Authentication complete. You can close this tab and return to MetroDeck.</p>",
                        "<script>setTimeout(function(){window.close();},1200);</script></div></body></html>"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                        html.len(),
                        html
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();

                    return Ok(DesktopOAuthCallbackResult {
                        callback_url: format!("http://127.0.0.1:{port}{path_and_query}"),
                        redirect_uri,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(80));
                }
                Err(err) => {
                    return Err(format!("OAuth callback listener failed: {err}"));
                }
            }
        }

        Err("Browser sign-in timed out after 3 minutes. Please try again.".to_string())
    }
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    #[cfg(not(mobile))]
    {
        desktop::open_browser(&url)
    }
    #[cfg(mobile)]
    {
        let _ = url;
        Err("open_external_url is desktop-only".to_string())
    }
}

#[tauri::command]
pub async fn desktop_oauth_loopback_start(
    auth_url_template: String,
) -> Result<DesktopOAuthCallbackResult, String> {
    #[cfg(not(mobile))]
    {
        tokio::task::spawn_blocking(move || desktop::run_loopback_oauth(auth_url_template))
            .await
            .map_err(|e| format!("OAuth task join failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        let _ = auth_url_template;
        Err("desktop_oauth_loopback_start is desktop-only".to_string())
    }
}

static CLI_RELAY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn run_cli_loopback_relay_listener(
    port: u16,
    expected_path: String,
    my_gen: u64,
) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    if port < 1024 {
        return Err("Refusing to bind privileged port".to_string());
    }
    // Bind BOTH IPv4 (127.0.0.1) and IPv6 ([::1]) so browsers resolving `localhost` to either
    // family on Windows 11 / macOS / Linux / Android never hit ERR_CONNECTION_REFUSED.
    // If one address family is already bound by a local CLI/WSL2 forwarder, keep the other.
    let mut listeners: Vec<TcpListener> = Vec::new();
    for bind_addr in [format!("127.0.0.1:{port}"), format!("[::1]:{port}")] {
        if let Ok(l) = TcpListener::bind(&bind_addr) {
            if l.set_nonblocking(true).is_ok() {
                listeners.push(l);
            }
        }
    }
    if listeners.is_empty() {
        return Err(format!(
            "Local callback port {port} is already bound by another process (direct callback active)"
        ));
    }

    let norm_expected = expected_path.trim().trim_end_matches('/').to_string();
    let deadline = Instant::now() + Duration::from_secs(180);

    while Instant::now() < deadline {
        if CLI_RELAY_GEN.load(Ordering::SeqCst) != my_gen {
            return Err("cancelled".to_string());
        }
        let mut accepted = None;
        for listener in &listeners {
            match listener.accept() {
                Ok((stream, _)) => {
                    accepted = Some(stream);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
        }
        if let Some(mut stream) = accepted {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let path_and_query = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/");
            let req_path = path_and_query
                .split('?')
                .next()
                .unwrap_or("/")
                .trim_end_matches('/');

            if !norm_expected.is_empty() && req_path != norm_expected {
                let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                continue;
            }

            #[cfg(mobile)]
            let html = concat!(
                "<!doctype html><html><head><meta charset=\"utf-8\">",
                "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
                "<title>Returning to MetroDeck</title></head>",
                "<body style=\"margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;",
                "font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;background:#060608;color:#f3f4fa\">",
                "<div style=\"max-width:340px;padding:26px 22px;border-radius:16px;background:#101116;border:1px solid #282a36;text-align:center\">",
                "<h2 style=\"margin:0 0 8px;font-size:17px;color:#34d399\">Signed in</h2>",
                "<p style=\"margin:0 0 14px;color:#a2a6b8;font-size:13px;line-height:1.45\">Returning to MetroDeck…</p>",
                "<a href=\"metrodeck://oauth-cli-callback\" style=\"display:inline-block;padding:10px 16px;border-radius:10px;background:#8b7dff;color:#fff;text-decoration:none;font-size:13px;font-weight:600\">Return to MetroDeck</a>",
                "<script>try{window.location.replace('metrodeck://oauth-cli-callback');}catch(e){}setTimeout(function(){window.close();},1200);</script>",
                "</div></body></html>"
            );
            #[cfg(not(mobile))]
            let html = concat!(
                "<!doctype html><html><head><meta charset=\"utf-8\">",
                "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
                "<title>Signed in to MetroDeck</title></head>",
                "<body style=\"margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;",
                "font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;background:#060608;color:#f3f4fa\">",
                "<div style=\"max-width:360px;padding:26px 24px;border-radius:16px;background:#101116;border:1px solid #282a36;text-align:center\">",
                "<h2 style=\"margin:0 0 8px;font-size:17px;color:#34d399\">Signed in</h2>",
                "<p style=\"margin:0;color:#a2a6b8;font-size:13px;line-height:1.5\">Authentication relayed to MetroDeck. You can close this browser tab and return to the app.</p>",
                "<script>setTimeout(function(){window.close();},1400);</script>",
                "</div></body></html>"
            );

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();

            return Ok(format!("http://localhost:{port}{path_and_query}"));
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    Err("Timed out waiting for browser callback".to_string())
}

#[tauri::command]
pub async fn cli_oauth_loopback_relay_listen(
    port: u16,
    expected_path: String,
) -> Result<String, String> {
    let my_gen = CLI_RELAY_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    // Brief pause so any superseded listener releases the port first
    tokio::time::sleep(std::time::Duration::from_millis(90)).await;
    tokio::task::spawn_blocking(move || run_cli_loopback_relay_listener(port, expected_path, my_gen))
        .await
        .map_err(|e| format!("Callback relay task failed: {e}"))?
}

#[tauri::command]
pub fn cli_oauth_loopback_relay_cancel() {
    CLI_RELAY_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::time::Duration;

    // Serialize tests that exercise the process-global CLI_RELAY_GEN atomic.
    static RELAY_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn pick_free_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = l.local_addr().unwrap().port();
        drop(l);
        port
    }

    fn send_raw_http_get(addr: &str, path: &str) -> String {
        let mut last_err = None;
        for _ in 0..30 {
            match TcpStream::connect(addr) {
                Ok(mut s) => {
                    s.set_read_timeout(Some(Duration::from_secs(3))).ok();
                    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
                    s.write_all(req.as_bytes()).unwrap();
                    s.flush().unwrap();
                    let mut resp = String::new();
                    let _ = s.read_to_string(&mut resp);
                    return resp;
                }
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        panic!("failed to connect to {addr}: {last_err:?}");
    }

    #[test]
    fn cli_loopback_relay_rejects_privileged_ports() {
        let _guard = RELAY_TEST_LOCK.lock().unwrap();
        let gen = CLI_RELAY_GEN.load(Ordering::SeqCst);
        let err = run_cli_loopback_relay_listener(80, "/callback".into(), gen).unwrap_err();
        assert!(err.contains("privileged port"), "unexpected error: {err}");
        let err443 = run_cli_loopback_relay_listener(443, "/callback".into(), gen).unwrap_err();
        assert!(err443.contains("privileged port"));
    }

    #[test]
    fn cli_loopback_relay_captures_ipv4_callback_and_ignores_favicon() {
        let _guard = RELAY_TEST_LOCK.lock().unwrap();
        let port = pick_free_port();
        let my_gen = CLI_RELAY_GEN.fetch_add(1, Ordering::SeqCst) + 1;

        let handle = std::thread::spawn(move || {
            run_cli_loopback_relay_listener(port, "/callback".into(), my_gen)
        });

        let addr = format!("127.0.0.1:{port}");
        // Non-matching favicon request must get 204 and keep the listener alive.
        let fav_resp = send_raw_http_get(&addr, "/favicon.ico");
        assert!(fav_resp.starts_with("HTTP/1.1 204 No Content"), "got: {fav_resp}");

        // Matching OAuth callback must return 200 HTML and resolve the listener.
        let cb_resp = send_raw_http_get(&addr, "/callback?code=CLAUDE123&state=s1");
        assert!(cb_resp.starts_with("HTTP/1.1 200 OK"), "got: {cb_resp}");
        assert!(cb_resp.contains("Signed in"));
        #[cfg(not(mobile))]
        assert!(
            !cb_resp.contains("metrodeck://"),
            "desktop relay page must not redirect to mobile custom scheme"
        );

        let result = handle.join().unwrap().expect("relay should capture callback");
        assert_eq!(result, format!("http://localhost:{port}/callback?code=CLAUDE123&state=s1"));
    }

    #[test]
    fn cli_loopback_relay_captures_ipv6_callback_on_dual_stack() {
        let _guard = RELAY_TEST_LOCK.lock().unwrap();
        // Verify IPv6 loopback is supported in this environment before running.
        if TcpListener::bind("[::1]:0").is_err() {
            return;
        }
        let port = pick_free_port();
        let my_gen = CLI_RELAY_GEN.fetch_add(1, Ordering::SeqCst) + 1;

        let handle = std::thread::spawn(move || {
            run_cli_loopback_relay_listener(port, "/callback".into(), my_gen)
        });

        let addr = format!("[::1]:{port}");
        let cb_resp = send_raw_http_get(&addr, "/callback?code=IPV6_OK&state=s2");
        assert!(cb_resp.starts_with("HTTP/1.1 200 OK"), "got: {cb_resp}");

        let result = handle.join().unwrap().expect("dual-stack relay should capture IPv6 callback");
        assert_eq!(result, format!("http://localhost:{port}/callback?code=IPV6_OK&state=s2"));
    }

    #[test]
    fn cli_loopback_relay_exits_cleanly_when_cancelled() {
        let _guard = RELAY_TEST_LOCK.lock().unwrap();
        let port = pick_free_port();
        let my_gen = CLI_RELAY_GEN.fetch_add(1, Ordering::SeqCst) + 1;

        let handle = std::thread::spawn(move || {
            run_cli_loopback_relay_listener(port, "/callback".into(), my_gen)
        });

        std::thread::sleep(Duration::from_millis(80));
        CLI_RELAY_GEN.fetch_add(1, Ordering::SeqCst);

        let err = handle.join().unwrap().unwrap_err();
        assert_eq!(err, "cancelled");
    }

    #[cfg(not(mobile))]
    #[test]
    fn open_browser_rejects_non_http_schemes() {
        assert!(desktop::open_browser("javascript:alert(1)").is_err());
        assert!(desktop::open_browser("file:///etc/passwd").is_err());
        assert!(desktop::open_browser("cmd://calc").is_err());
    }
}
