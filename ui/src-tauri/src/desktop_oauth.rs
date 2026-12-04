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
