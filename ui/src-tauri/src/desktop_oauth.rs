//! Native Desktop Loopback OAuth2 + PKCE Callback Listener (`127.0.0.1:<ephemeral>`).
//!
//! Enables zero-chicken-and-egg Google/GitHub/GitLab sign-in on Windows, macOS, and Linux
//! desktop apps even when connecting to an OIDC-protected remote daemon (e.g., homelab)
//! whose own `/api/v1/*` routes require a valid Bearer JWT before accepting requests.

use serde::Serialize;

const SECURITY_HEADERS: &str =
    "Referrer-Policy: no-referrer\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n";

const DAEMON_DEFAULT_PORT: u16 = 8420;

fn is_http_get_request(first_line: &str) -> bool {
    first_line.split_whitespace().next() == Some("GET")
}

fn is_valid_loopback_host_header(req: &str, expected_port: u16) -> bool {
    let header_block = req.split("\r\n\r\n").next().unwrap_or(req);
    let mut host_val: Option<&str> = None;
    for line in header_block.lines().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("host") {
                if host_val.is_some() {
                    // Reject duplicate Host headers
                    return false;
                }
                host_val = Some(val.trim());
            }
        }
    }
    let Some(raw_host) = host_val else {
        return false;
    };
    let lower = raw_host.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("[::1]") {
        return rest.is_empty()
            || rest
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                == Some(expected_port);
    }
    let (host, port_opt) = match lower.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (lower.as_str(), None),
    };
    if host != "localhost" && host != "127.0.0.1" {
        return false;
    }
    match port_opt {
        None => true,
        Some(p) => p.parse::<u16>().ok() == Some(expected_port),
    }
}

fn is_oauth_callback_path(path_and_query: &str) -> bool {
    path_and_query == "/api/v1/account/oauth/callback"
        || path_and_query.starts_with("/api/v1/account/oauth/callback?")
}

#[cfg_attr(mobile, allow(dead_code))]
fn percent_decode_strict(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("Truncated percent-encoding in editor URI".to_string());
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or_else(|| "Invalid percent-encoding hex digit in editor URI".to_string())?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or_else(|| "Invalid percent-encoding hex digit in editor URI".to_string())?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "Invalid UTF-8 in percent-decoded editor URI".to_string())
}

#[cfg_attr(mobile, allow(dead_code))]
fn is_safe_ssh_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 128 {
        return false;
    }
    let bytes = host.as_bytes();
    bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b':' | b'-'))
}

#[cfg_attr(mobile, allow(dead_code))]
fn strip_trailing_line_col(seg: &str) -> &str {
    // Strip optional `:line` or `:line:col` suffix on the final filename segment before checking `.` / `..`.
    if let Some((base, col)) = seg.rsplit_once(':') {
        if !col.is_empty() && col.bytes().all(|b| b.is_ascii_digit()) {
            if let Some((base2, line)) = base.rsplit_once(':') {
                if !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) {
                    return base2;
                }
            }
            return base;
        }
    }
    seg
}

#[cfg_attr(mobile, allow(dead_code))]
fn is_safe_canonical_editor_path(raw_path: &str) -> bool {
    if !raw_path.starts_with('/') || raw_path.starts_with("//") {
        return false;
    }
    if raw_path.contains('\\') || raw_path.contains('?') || raw_path.contains('#') {
        return false;
    }
    let segments: Vec<&str> = raw_path[1..].split('/').collect();
    if segments.is_empty() {
        return false;
    }
    let first_is_drive = segments[0].len() == 2
        && segments[0].as_bytes()[0].is_ascii_alphabetic()
        && segments[0].as_bytes()[1] == b':';
    if first_is_drive && segments.len() < 2 {
        return false;
    }
    let last_idx = segments.len() - 1;
    for (idx, raw_seg) in segments.iter().enumerate() {
        if raw_seg.is_empty() {
            return false;
        }
        let Ok(decoded) = percent_decode_strict(raw_seg) else {
            return false;
        };
        if decoded.is_empty()
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.chars().any(|c| c.is_control() || c == '\0')
        {
            return false;
        }
        if decoded == "." || decoded == ".." {
            return false;
        }
        if idx == last_idx {
            let base = strip_trailing_line_col(&decoded);
            if base == "." || base == ".." {
                return false;
            }
        }
    }
    true
}

#[cfg_attr(mobile, allow(dead_code))]
fn validate_editor_uri(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return Err("Refusing to open empty or oversized editor URI".to_string());
    }
    if trimmed.chars().any(|c| {
        c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '\0' | '\\')
    }) {
        return Err(
            "Refusing to open editor URI containing whitespace, quotes, backslashes, or control characters"
                .to_string(),
        );
    }
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|e| format!("Invalid editor URI: {e}"))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.fragment().is_some()
    {
        return Err("Refusing editor URI with credentials, port, or fragment".to_string());
    }
    let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
        return Err("Editor URI missing scheme separator".to_string());
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    match scheme.as_str() {
        "vscode" | "vscode-insiders" | "cursor" | "windsurf" | "antigravity" | "vscodium" => {
            if rest.contains('?') || rest.contains('#') {
                return Err("Refusing VS Code-family editor URI with query or fragment".to_string());
            }
            let Some((authority, tail)) = rest.split_once('/') else {
                return Err("Editor URI missing file path".to_string());
            };
            if authority.contains('@') || authority.contains(':') {
                return Err("Refusing editor URI with unexpected authority syntax".to_string());
            }
            let raw_path = format!("/{tail}");
            match authority.to_ascii_lowercase().as_str() {
                "file" => {
                    if !is_safe_canonical_editor_path(&raw_path) {
                        return Err("Refusing unsafe or non-canonical file path in editor URI".to_string());
                    }
                }
                "vscode-remote" => {
                    let Some(after_prefix) = raw_path.strip_prefix("/ssh-remote+") else {
                        return Err(
                            "Refusing vscode-remote authority outside ssh-remote+ target".to_string(),
                        );
                    };
                    let Some((raw_host, file_tail)) = after_prefix.split_once('/') else {
                        return Err("Missing remote path in ssh-remote+ editor URI".to_string());
                    };
                    let decoded_host = percent_decode_strict(raw_host)?;
                    if !is_safe_ssh_host(&decoded_host) {
                        return Err(format!(
                            "Refusing unsafe SSH host '{decoded_host}' in editor URI"
                        ));
                    }
                    if !is_safe_canonical_editor_path(&format!("/{file_tail}")) {
                        return Err("Refusing unsafe remote file path in editor URI".to_string());
                    }
                }
                other => {
                    return Err(format!(
                        "Refusing unsupported authority '{other}' for '{scheme}' editor URI"
                    ));
                }
            }
        }
        "zed" => {
            if rest.contains('?') || rest.contains('#') {
                return Err("Refusing Zed editor URI with query or fragment".to_string());
            }
            let Some((authority, tail)) = rest.split_once('/') else {
                return Err("Zed editor URI missing path".to_string());
            };
            if authority.contains('@') || authority.contains(':') {
                return Err("Refusing Zed editor URI with unexpected authority syntax".to_string());
            }
            match authority.to_ascii_lowercase().as_str() {
                "file" => {
                    if !is_safe_canonical_editor_path(&format!("/{tail}")) {
                        return Err("Refusing unsafe file path in Zed editor URI".to_string());
                    }
                }
                "ssh" => {
                    let Some((raw_host, file_tail)) = tail.split_once('/') else {
                        return Err("Missing remote path in zed://ssh URI".to_string());
                    };
                    let decoded_host = percent_decode_strict(raw_host)?;
                    if !is_safe_ssh_host(&decoded_host) {
                        return Err(format!(
                            "Refusing unsafe SSH host '{decoded_host}' in zed://ssh URI"
                        ));
                    }
                    if !is_safe_canonical_editor_path(&format!("/{file_tail}")) {
                        return Err("Refusing unsafe remote path in zed://ssh URI".to_string());
                    }
                }
                other => {
                    return Err(format!(
                        "Refusing unsupported authority '{other}' for 'zed' editor URI"
                    ));
                }
            }
        }
        "subl" => {
            if rest.contains('#') {
                return Err("Refusing Sublime editor URI with fragment".to_string());
            }
            let Some((authority, query)) = rest.split_once('?') else {
                return Err("Sublime editor URI must use subl://open?url=file:///...".to_string());
            };
            if !authority.eq_ignore_ascii_case("open") || query.is_empty() {
                return Err("Refusing unsupported Sublime editor URI authority".to_string());
            }
            let mut seen_url = false;
            let mut seen_line = false;
            for pair in query.split('&') {
                let Some((k, v)) = pair.split_once('=') else {
                    return Err("Malformed query parameter in subl:// URI".to_string());
                };
                match k {
                    "url" => {
                        if seen_url {
                            return Err("Duplicate url parameter in subl:// URI".to_string());
                        }
                        if v.len() < 8
                            || !v[..7].eq_ignore_ascii_case("file://")
                            || v.as_bytes()[7] != b'/'
                            || v[7..].starts_with("//")
                        {
                            return Err("subl:// url parameter must be a single local file:/// path".to_string());
                        }
                        if !is_safe_canonical_editor_path(&v[7..]) {
                            return Err("Refusing unsafe file path in subl:// URI".to_string());
                        }
                        seen_url = true;
                    }
                    "line" => {
                        if seen_line
                            || v.is_empty()
                            || v.len() > 9
                            || !v.bytes().all(|b| b.is_ascii_digit())
                            || v.parse::<u32>().unwrap_or(0) == 0
                        {
                            return Err("Invalid line parameter in subl:// URI".to_string());
                        }
                        seen_line = true;
                    }
                    other => {
                        return Err(format!(
                            "Refusing unsupported query parameter '{other}' in subl:// URI"
                        ));
                    }
                }
            }
            if !seen_url {
                return Err("Missing url parameter in subl:// URI".to_string());
            }
        }
        other => {
            return Err(format!("Refusing unsupported editor URI scheme '{other}'"));
        }
    }
    // Preserve exact percent-encoding/path formatting from the validated URI string.
    Ok(trimmed.to_string())
}

#[cfg_attr(mobile, allow(dead_code))]
fn validate_external_browser_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Refusing to open empty URL in system browser".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '\0'))
    {
        return Err(
            "Refusing to open URL containing whitespace, quotes, or control characters".to_string(),
        );
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("Invalid URL for system browser: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Refusing to open non-HTTP(S) URL in system browser".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("Refusing to open URL without a valid host".to_string());
    }
    Ok(parsed.as_str().to_string())
}

#[cfg_attr(mobile, allow(dead_code))]
fn validate_auth_url_template(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid OAuth auth_url_template".to_string());
    }
    let probe = trimmed
        .replace("%7BREDIRECT_URI%7D", "http%3A%2F%2F127.0.0.1%3A8080%2Fcb")
        .replace("{REDIRECT_URI}", "http%3A%2F%2F127.0.0.1%3A8080%2Fcb");
    let parsed = reqwest::Url::parse(&probe)
        .map_err(|e| format!("Invalid OAuth auth_url_template URL: {e}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            let host = parsed.host_str().unwrap_or("");
            if host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "::1"
                || host == "[::1]"
            {
                Ok(())
            } else {
                Err(
                    "OAuth auth_url_template must use https:// (plaintext http:// is only allowed for loopback dev endpoints)"
                        .to_string(),
                )
            }
        }
        other => Err(format!(
            "Refusing unsupported OAuth auth_url_template scheme '{other}'"
        )),
    }
}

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

    fn launch_os_uri(safe_url: &str, kind: &str) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            // Use System32 rundll32.exe url.dll,FileProtocolHandler so query params with `&` are
            // never misinterpreted as cmd.exe command separators and PATH cannot be hijacked.
            let root = std::env::var_os("SystemRoot")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
            let rundll = root.join("System32").join("rundll32.exe");
            let mut cmd = Command::new(rundll);
            cmd.args(["url.dll,FileProtocolHandler", safe_url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            cmd.spawn()
                .map_err(|e| format!("Failed to open {kind} on Windows: {e}"))?;
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(safe_url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to open {kind} on macOS: {e}"))?;
            return Ok(());
        }

        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(safe_url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to open {kind} via xdg-open: {e}"))?;
            return Ok(());
        }
    }

    pub fn open_browser(url: &str) -> Result<(), String> {
        let safe_url = validate_external_browser_url(url)?;
        launch_os_uri(&safe_url, "browser")
    }

    pub fn open_editor_uri(url: &str) -> Result<(), String> {
        let safe_url = validate_editor_uri(url)?;
        launch_os_uri(&safe_url, "editor URI")
    }

    pub fn run_loopback_oauth(
        auth_url_template: String,
    ) -> Result<DesktopOAuthCallbackResult, String> {
        validate_auth_url_template(&auth_url_template)?;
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
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    if !is_http_get_request(first_line) {
                        let resp = format!(
                            "HTTP/1.1 405 Method Not Allowed\r\nAllow: GET\r\n{SECURITY_HEADERS}Content-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }
                    if !is_valid_loopback_host_header(&req, port) {
                        let resp = format!(
                            "HTTP/1.1 403 Forbidden\r\n{SECURITY_HEADERS}Content-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }
                    let path_and_query = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");

                    if !is_oauth_callback_path(path_and_query) {
                        let resp = format!(
                            "HTTP/1.1 204 No Content\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n"
                        );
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
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n{}",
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
pub fn open_editor_uri(url: String) -> Result<(), String> {
    #[cfg(not(mobile))]
    {
        desktop::open_editor_uri(&url)
    }
    #[cfg(mobile)]
    {
        let _ = url;
        Err("open_editor_uri is desktop-only".to_string())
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
    if port == DAEMON_DEFAULT_PORT {
        return Err(format!(
            "Refusing to bind MetroDeck daemon port {DAEMON_DEFAULT_PORT}"
        ));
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

    let norm_expected = {
        let trimmed = expected_path.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    };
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
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            if !is_http_get_request(first_line) {
                let resp = format!(
                    "HTTP/1.1 405 Method Not Allowed\r\nAllow: GET\r\n{SECURITY_HEADERS}Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                continue;
            }
            if !is_valid_loopback_host_header(&req, port) {
                let resp = format!(
                    "HTTP/1.1 403 Forbidden\r\n{SECURITY_HEADERS}Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                continue;
            }
            let path_and_query = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/");
            let req_path = {
                let raw = path_and_query
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .trim_end_matches('/');
                if raw.is_empty() { "/" } else { raw }
            };

            if req_path != norm_expected {
                let resp = format!(
                    "HTTP/1.1 204 No Content\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n"
                );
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
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n{}",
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

    fn send_raw_http(addr: &str, method: &str, path: &str, host: &str) -> String {
        let mut last_err = None;
        for _ in 0..30 {
            match TcpStream::connect(addr) {
                Ok(mut s) => {
                    s.set_read_timeout(Some(Duration::from_secs(3))).ok();
                    let req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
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
    fn cli_loopback_relay_blocks_daemon_port_8420() {
        let _guard = RELAY_TEST_LOCK.lock().unwrap();
        let gen = CLI_RELAY_GEN.load(Ordering::SeqCst);
        let err = run_cli_loopback_relay_listener(8420, "/callback".into(), gen).unwrap_err();
        assert!(err.contains("8420"), "unexpected error: {err}");
    }

    #[test]
    fn cli_loopback_relay_blocks_dns_rebinding_non_get_and_root_favicon() {
        let _guard = RELAY_TEST_LOCK.lock().unwrap();
        let port = pick_free_port();
        let my_gen = CLI_RELAY_GEN.fetch_add(1, Ordering::SeqCst) + 1;

        let handle = std::thread::spawn(move || {
            run_cli_loopback_relay_listener(port, "/".into(), my_gen)
        });

        let addr = format!("127.0.0.1:{port}");
        // Non-GET method must get 405 and keep listening
        let post_resp = send_raw_http(&addr, "POST", "/?code=x", "localhost");
        assert!(post_resp.starts_with("HTTP/1.1 405"), "got: {post_resp}");
        assert!(post_resp.contains("Referrer-Policy: no-referrer"));
        assert!(post_resp.contains("X-Content-Type-Options: nosniff"));

        // Non-loopback Host header (DNS rebinding) must get 403 and keep listening
        let rebind_resp = send_raw_http(&addr, "GET", "/?code=x", "evil.example.com");
        assert!(rebind_resp.starts_with("HTTP/1.1 403"), "got: {rebind_resp}");

        // /favicon.ico must NOT resolve a callback expecting "/"
        let fav_resp = send_raw_http(&addr, "GET", "/favicon.ico", &format!("127.0.0.1:{port}"));
        assert!(fav_resp.starts_with("HTTP/1.1 204"), "got: {fav_resp}");

        // Valid GET to "/" with loopback Host resolves and includes security headers
        let ok_resp = send_raw_http(&addr, "GET", "/?code=ROOT_OK&state=s3", &format!("[::1]:{port}"));
        assert!(ok_resp.starts_with("HTTP/1.1 200 OK"), "got: {ok_resp}");
        assert!(ok_resp.contains("Referrer-Policy: no-referrer"));
        assert!(ok_resp.contains("Cache-Control: no-store"));
        assert!(ok_resp.contains("X-Content-Type-Options: nosniff"));

        let result = handle.join().unwrap().expect("root callback should resolve");
        assert_eq!(result, format!("http://localhost:{port}/?code=ROOT_OK&state=s3"));
    }

    #[test]
    fn auth_url_template_validation_enforces_https_or_loopback() {
        assert!(validate_auth_url_template("https://accounts.google.com/o/oauth2/v2/auth?redirect_uri={REDIRECT_URI}").is_ok());
        assert!(validate_auth_url_template("http://127.0.0.1:9000/auth?redirect_uri=%7BREDIRECT_URI%7D").is_ok());
        assert!(validate_auth_url_template("http://localhost:9000/auth").is_ok());
        assert!(validate_auth_url_template("http://evil.example.com/auth").is_err());
        assert!(validate_auth_url_template("javascript:alert(1)").is_err());
        assert!(validate_auth_url_template("file:///etc/passwd").is_err());
    }

    #[test]
    fn external_url_host_port_and_callback_path_validation() {
        assert!(validate_external_browser_url("https://accounts.google.com/o/oauth2/v2/auth?a=1&b=2").is_ok());
        assert!(validate_external_browser_url("http://127.0.0.1:8080/cb").is_ok());
        for bad in [
            "",
            "https://example.com/foo bar",
            "https://example.com/\"evil\"",
            "https://example.com/'evil'",
            "https://example.com/`whoami`",
            "https://example.com/line\nbreak",
            "https://example.com/null\0byte",
            "javascript:alert(1)",
            "file:///etc/passwd",
        ] {
            assert!(
                validate_external_browser_url(bad).is_err(),
                "expected rejection for external URL: {bad:?}"
            );
        }

        // Exact bound port check (bare loopback stays valid for existing test/client compat)
        assert!(is_valid_loopback_host_header("GET / HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n", 43210));
        assert!(is_valid_loopback_host_header("GET / HTTP/1.1\r\nHost: localhost:43210\r\n\r\n", 43210));
        assert!(is_valid_loopback_host_header("GET / HTTP/1.1\r\nHost: [::1]:43210\r\n\r\n", 43210));
        assert!(is_valid_loopback_host_header("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", 43210));
        assert!(!is_valid_loopback_host_header("GET / HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\r\n", 43210));
        assert!(!is_valid_loopback_host_header("GET / HTTP/1.1\r\nHost: [::1]:9999\r\n\r\n", 43210));

        // Exact OAuth callback path boundary
        assert!(is_oauth_callback_path("/api/v1/account/oauth/callback"));
        assert!(is_oauth_callback_path("/api/v1/account/oauth/callback?code=abc&state=123"));
        assert!(!is_oauth_callback_path("/api/v1/account/oauth/callback-evil"));
        assert!(!is_oauth_callback_path("/api/v1/account/oauth/callback/extra"));
    }

    #[test]
    fn editor_uri_validation_allowlists_supported_schemes_only() {
        for good in [
            "vscode://file/Users/dev/project/src/main.rs:42",
            "vscode://vscode-remote/ssh-remote+user%40homelab/srv/app/lib.rs:10",
            "vscode-insiders://file/C:/Users/dev/file.ts:12",
            "cursor://file/home/dev/repo/index.ts",
            "windsurf://file/home/dev/repo/index.ts:8",
            "antigravity://file/home/dev/repo/index.ts:3",
            "zed://file/home/dev/repo/main.rs:15",
            "zed://ssh/user%40homelab/srv/app/main.rs:15",
            "vscodium://file/home/dev/repo/app.vue",
            "subl://open?url=file:///home/dev/repo/app.vue&line=9",
        ] {
            assert!(
                validate_editor_uri(good).is_ok(),
                "expected valid editor URI: {good:?}"
            );
        }
        for bad in [
            "",
            "https://example.com/file.rs",
            "http://127.0.0.1:8420/file.rs",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "cmd://calc",
            "vscode://file/path with spaces.rs",
            "vscode://file/\"quoted\"",
            "vscode://file/'quoted'",
            "vscode://file/`whoami`",
            "vscode://file/line\nbreak",
            "vscode://file/null\0byte",
            // Extension handler / arbitrary authority smuggling
            "vscode://vscode.git/clone?url=https://evil.example.com/repo.git",
            "cursor://vscode.git/clone?url=https://evil.example.com/repo.git",
            "vscode://ms-vscode.remote-repositories/open?repo=evil",
            "vscode://vscode-remote/wsl+Ubuntu/etc/passwd",
            "zed://extension/install/evil",
            "subl://evil?url=file:///etc/passwd",
            // UNC / SMB paths
            "vscode://file//attacker.com/share/payload.ts",
            "cursor://file//10.0.0.1/share/a.ts",
            "zed://file//attacker.com/share/a.rs",
            "subl://open?url=file:////attacker.com/share/a.txt",
            "subl://open?url=file://///attacker.com/share/a.txt",
            "subl://open?url=https://evil.example.com/a.txt",
            "subl://open?url=file:///home/dev/a.txt&command=exec",
            // Path traversal (raw and percent-encoded)
            "vscode://file/home/dev/../../etc/passwd",
            "vscode://file/home/dev/%2e%2e/etc/passwd",
            "vscode://file/home/dev/./secret.txt",
            "vscode://vscode-remote/ssh-remote+user%40homelab/srv/../etc/passwd",
            "zed://ssh/user%40homelab/srv/%2e%2e/etc/passwd",
            "subl://open?url=file:///home/dev/../../etc/passwd",
            // SSH option injection / unsafe remote host
            "vscode://vscode-remote/ssh-remote+-oProxyCommand=id/srv/app/a.rs",
            "zed://ssh/-oProxyCommand=id/srv/app/a.rs",
            "vscode://vscode-remote/ssh-remote+user%2Fevil/srv/app/a.rs",
        ] {
            assert!(
                validate_editor_uri(bad).is_err(),
                "expected rejection for editor URI: {bad:?}"
            );
        }
    }
}
