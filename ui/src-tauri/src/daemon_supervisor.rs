//! Desktop Core Daemon Supervisor (`metrodeck-daemon`) with WSL2 & Native OS backend support.
//!
//! All process-spawning and filesystem logic is gated with `#[cfg(not(mobile))]` so that
//! Tauri v2 Android/iOS builds compile cleanly with zero desktop dependencies.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonSupervisorConfig {
    /// `"native"` (default on desktop, including Windows when bundled `metrodeck-daemon.exe` is present)
    /// or `"wsl2"` (explicit opt-in on Windows, or fallback when no native binary is bundled).
    #[serde(default = "default_backend")]
    pub backend: String,
    /// Optional specific WSL2 distro name (e.g. `"Ubuntu"`). `None` uses the default WSL distro.
    #[serde(default)]
    pub wsl_distro: Option<String>,
    /// Daemon listen address (default `"127.0.0.1:8420"`).
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    /// Automatically start the local `metrodeck-daemon` when the desktop app launches.
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// Automatically check for and apply newer local `metrodeck-daemon` binaries.
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// Optional explicit binary path (Windows path for native, Linux path for WSL2).
    #[serde(default)]
    pub custom_binary_path: Option<String>,
    /// Optional explicit SQLite DB path.
    #[serde(default)]
    pub db_path: Option<String>,
    /// "Host mode": keep the daemon running after the app quits and start it at login
    /// (macOS LaunchAgent / Linux systemd user unit). Off by default: quitting the app
    /// stops the daemon it started.
    #[serde(default)]
    pub host_mode: bool,
    /// The daemon this client is pointed at, when it is not this machine's own.
    ///
    /// Set it and the app stops supervising a local daemon entirely: no spawn, no update check,
    /// no WSL probe. The desktop still *has* a daemon by default — that is the point of the
    /// design — but a client deliberately attached to another machine should not also run one it
    /// never talks to.
    #[serde(default)]
    pub remote_server_url: Option<String>,
}

/// Whether this client supervises its own daemon.
///
/// False only when it is pointed at another machine. An empty or whitespace value is not a
/// configuration — it is an empty text field — so it reads as "no remote" rather than silently
/// disabling the local daemon.
///
/// A loopback address is still this machine, so it does not count as remote: pointing at
/// `127.0.0.1:8420` is exactly the default arrangement, and treating it as remote would stop the
/// app from starting the daemon it is about to talk to.
pub fn supervises_own_daemon(remote_server_url: Option<&str>) -> bool {
    let Some(raw) = remote_server_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let after_scheme = match raw.find("://") {
        Some(i) => &raw[i + 3..],
        None => raw,
    };
    let authority = after_scheme.split('/').next().unwrap_or("");
    // Split off a port only when the last colon is not inside an IPv6 literal.
    let host_part = match authority.rfind(':') {
        Some(i) if !authority[i + 1..].contains(']') => &authority[..i],
        _ => authority,
    };
    let host = host_part
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    // Loopback is this machine, so a client pointed there still supervises its own daemon — that
    // is the default arrangement, and reading it as remote would stop the app from starting the
    // very daemon it is about to talk to.
    matches!(
        host.as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" | ""
    )
}

fn default_backend() -> String {
    "native".to_string()
}

/// Pure backend-default selector for Windows when no `supervisor.json` exists yet:
/// prefer the bundled/installed native `metrodeck-daemon.exe` (which updates in lockstep with
/// `MetroDeck.exe`), falling back to `"wsl2"` only on dev/unbundled installs with WSL distros.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn resolve_default_windows_backend(
    has_native_binary: bool,
    has_wsl_distros: bool,
) -> &'static str {
    if has_native_binary {
        "native"
    } else if has_wsl_distros {
        "wsl2"
    } else {
        "native"
    }
}

fn default_bind_addr() -> String {
    "127.0.0.1:8420".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for DaemonSupervisorConfig {
    fn default() -> Self {
        Self {
            backend: default_backend(),
            wsl_distro: None,
            bind_addr: default_bind_addr(),
            auto_start: true,
            auto_update: true,
            custom_binary_path: None,
            db_path: None,
            host_mode: false,
            remote_server_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonSupervisorStatus {
    pub supported: bool,
    pub os: String,
    pub config: DaemonSupervisorConfig,
    pub running: bool,
    pub running_version: Option<String>,
    pub available_wsl_distros: Vec<String>,
    pub detected_binary_path: Option<String>,
    pub update_available: bool,
    pub available_version: Option<String>,
    pub last_action: Option<String>,
    pub detail: String,
    /// Whether Host mode can be enabled on this OS.
    #[serde(default)]
    pub host_mode_supported: bool,
    /// Daemon copy managed by the app (installed from the bundled sidecar).
    #[serde(default)]
    pub installed_binary_path: Option<String>,
    /// Daemon shipped inside the app bundle, if any.
    #[serde(default)]
    pub bundled_binary_path: Option<String>,
    /// Log file the app-managed daemon writes to.
    #[serde(default)]
    pub log_path: Option<String>,
}

/// Result of installing / upgrading the app-managed daemon from the bundled sidecar.
#[derive(Debug, Clone, Serialize)]
pub struct DaemonInstallResult {
    /// `"installed"`, `"upgraded"`, `"up_to_date"`, `"custom"` or `"no_bundle"`.
    pub action: String,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SetDaemonBackendArgs {
    pub backend: Option<String>,
    pub wsl_distro: Option<String>,
    pub bind_addr: Option<String>,
    pub auto_start: Option<bool>,
    pub auto_update: Option<bool>,
    pub custom_binary_path: Option<String>,
    pub db_path: Option<String>,
    /// Empty string clears any legacy remote server URL so Desktop supervises its own local core.
    pub remote_server_url: Option<String>,
}

// ============================================================================
// Desktop implementation (Windows / Linux / macOS)
// ============================================================================

#[cfg(not(mobile))]
mod desktop {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};

    pub type HealthProbeResult = (bool, Option<String>, String);

    const DEFAULT_HEALTH_WAIT: Duration = Duration::from_secs(6);
    const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(150);

    /// Serializes startup auto-ensure, UI `ensure_local_daemon`, and `restart_local_daemon`
    /// so concurrent callers never double-spawn `metrodeck-daemon` on the same port.
    fn spawn_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[cfg(target_os = "windows")]
    use std::os::windows::process::CommandExt;

    #[cfg(target_os = "windows")]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn apply_no_window(_cmd: &mut Command) {
        _cmd.stdin(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            _cmd.creation_flags(CREATE_NO_WINDOW);
        }
    }

    fn config_file_path() -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata)
                    .join("metrodeck")
                    .join("supervisor.json");
            }
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg)
                .join("metrodeck")
                .join("supervisor.json");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("metrodeck")
                .join("supervisor.json");
        }
        PathBuf::from("metrodeck-supervisor.json")
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    fn windows_system_root() -> PathBuf {
        std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(super) fn windows_root_exe(rel: &str) -> PathBuf {
        windows_system_root().join(rel)
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    fn system32_exe(rel: &str) -> PathBuf {
        windows_system_root().join("System32").join(rel)
    }

    #[cfg(unix)]
    pub(super) fn resolve_unix_bin(candidates: &[&str], fallback: &str) -> PathBuf {
        for candidate in candidates {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return p;
            }
        }
        PathBuf::from(fallback)
    }

    fn allow_nonloopback_bind() -> bool {
        std::env::var("METRODECK_ALLOW_NONLOOPBACK_BIND")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    }

    fn reject_control_chars(label: &str, value: &str) -> Result<(), String> {
        if value.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(format!("{label} must not contain CR, LF, or NUL characters"));
        }
        Ok(())
    }

    /// Strict allowlist for custom daemon executable filenames:
    /// - Unix/WSL (`require_windows_exe == false`): `metrodeck-daemon`, `ae-daemon`, or
    ///   `metrodeck-daemon-<safe_suffix>` / `ae-daemon-<safe_suffix>` with NO dots or script extensions.
    /// - Windows (`require_windows_exe == true`): the same stems with a required `.exe` extension.
    pub fn is_allowed_daemon_filename(file_name: &str, require_windows_exe: bool) -> bool {
        let lower = file_name.trim().to_ascii_lowercase();
        let stem = if require_windows_exe {
            let Some(s) = lower.strip_suffix(".exe") else {
                return false;
            };
            s
        } else {
            lower.as_str()
        };
        if stem.contains('.') {
            return false;
        }
        if stem == "metrodeck-daemon" || stem == "ae-daemon" {
            return true;
        }
        let suffix = stem
            .strip_prefix("metrodeck-daemon-")
            .or_else(|| stem.strip_prefix("ae-daemon-"));
        match suffix {
            Some(suf) if !suf.is_empty() && suf.len() <= 64 => suf
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
            _ => false,
        }
    }

    fn is_reparse_or_symlink(path: &std::path::Path) -> bool {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return true;
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            return (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    fn is_world_writable(path: &std::path::Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(path) {
                return (meta.permissions().mode() & 0o002) != 0;
            }
            false
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            false
        }
    }

    fn has_executable_magic_bytes(path: &std::path::Path, require_pe: bool) -> Result<(), String> {
        let mut f = fs::File::open(path)
            .map_err(|e| format!("Failed to open custom_binary_path for verification: {e}"))?;
        let mut header = [0u8; 4];
        let n = f
            .read(&mut header)
            .map_err(|e| format!("Failed to read custom_binary_path header: {e}"))?;
        if n < 2 {
            return Err("custom_binary_path is too small to be a valid executable".to_string());
        }
        if header[0] == b'#' && header[1] == b'!' {
            return Err("custom_binary_path must not be a shebang (#!) script".to_string());
        }
        if require_pe {
            if header[0] == b'M' && header[1] == b'Z' {
                return Ok(());
            }
            return Err("custom_binary_path must be a valid Windows PE (.exe) binary".to_string());
        }
        if n < 4 {
            return Err("custom_binary_path is not a valid native executable binary".to_string());
        }
        let is_elf = header == [0x7f, b'E', b'L', b'F'];
        let is_macho = matches!(
            header,
            [0xfe, 0xed, 0xfa, 0xce]
                | [0xce, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe]
                | [0xbe, 0xba, 0xfe, 0xca]
                | [0xca, 0xfe, 0xba, 0xbf]
                | [0xbf, 0xba, 0xfe, 0xca]
        );
        if is_elf || is_macho {
            Ok(())
        } else {
            Err(
                "custom_binary_path must be a native ELF or Mach-O executable (scripts and non-executables are rejected)"
                    .to_string(),
            )
        }
    }

    fn path_has_allowed_daemon_filename(path_str: &str) -> bool {
        let name = path_str.rsplit(['/', '\\']).next().unwrap_or("");
        is_allowed_daemon_filename(name, cfg!(target_os = "windows"))
    }

    fn sanitize_loaded_config(mut cfg: DaemonSupervisorConfig) -> DaemonSupervisorConfig {
        if validate_supervisor_bind_addr(&cfg.bind_addr).is_err() {
            cfg.bind_addr = default_bind_addr();
        }
        if let Some(ref db) = cfg.db_path {
            if reject_control_chars("db_path", db).is_err() {
                cfg.db_path = None;
            }
        }
        if let Some(ref custom) = cfg.custom_binary_path {
            let trimmed = custom.trim();
            if trimmed.is_empty() {
                cfg.custom_binary_path = None;
            } else {
                let valid = if cfg.backend == "wsl2" && cfg!(target_os = "windows") && trimmed.starts_with('/') {
                    validate_wsl_custom_binary_path(trimmed).ok()
                } else {
                    validate_custom_binary_path(trimmed).ok()
                };
                cfg.custom_binary_path = valid;
            }
        }
        cfg
    }

    /// Reads saved `supervisor.json` or returns defaults without probing WSL2.
    /// Useful for callers (such as `tray_snapshot` or app exit) that only need
    /// `bind_addr` / `host_mode` and must never spawn `wsl.exe`.
    pub fn load_config_fast() -> DaemonSupervisorConfig {
        let path = config_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<DaemonSupervisorConfig>(&raw) {
                return sanitize_loaded_config(cfg);
            }
        }
        DaemonSupervisorConfig::default()
    }

    pub fn load_config() -> DaemonSupervisorConfig {
        let path = config_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<DaemonSupervisorConfig>(&raw) {
                return sanitize_loaded_config(cfg);
            }
        }
        #[allow(unused_mut)]
        let mut cfg = DaemonSupervisorConfig::default();
        // On Windows, prefer the bundled/installed native `metrodeck-daemon.exe` (which stays
        // in lockstep with MetroDeck.exe updates); only fall back to `"wsl2"` by default when
        // no native binary is present and WSL2 distros exist.
        // Short-circuit before calling `list_wsl_distros()` whenever a native binary is present
        // so normal Windows installs never spawn `wsl.exe`.
        #[cfg(target_os = "windows")]
        {
            let has_native = bundled_binary_path().is_some()
                || installed_binary_path().is_some_and(|p| p.exists());
            let has_wsl = if has_native {
                false
            } else {
                !list_wsl_distros().is_empty()
            };
            cfg.backend = resolve_default_windows_backend(has_native, has_wsl).to_string();
        }
        cfg
    }

    pub fn save_config(cfg: &DaemonSupervisorConfig) -> Result<(), String> {
        let path = config_file_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create config dir failed: {e}"))?;
        }
        let body = serde_json::to_string_pretty(cfg)
            .map_err(|e| format!("serialize supervisor config failed: {e}"))?;
        fs::write(&path, body).map_err(|e| format!("write supervisor config failed: {e}"))
    }

    /// Decode HTTP/1.1 `Transfer-Encoding: chunked` body if present.
    pub fn decode_chunked_body(raw: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = raw;
        loop {
            let (size_line, after_size) = rest.split_once("\r\n")?;
            let size_hex = size_line.split(';').next()?.trim();
            let size = usize::from_str_radix(size_hex, 16).ok()?;
            if size == 0 {
                return Some(out);
            }
            if after_size.len() < size + 2 {
                return None;
            }
            out.push_str(&after_size[..size]);
            rest = &after_size[size..];
            rest = rest.strip_prefix("\r\n")?;
        }
    }

    /// Sort resolved `SocketAddr`s so IPv4 addresses (e.g. `127.0.0.1`) are tried ahead of
    /// IPv6 addresses (e.g. `[::1]`) while preserving relative order within each family.
    /// Prevents Windows from burning a closed-port timeout on `[::1]` before trying `127.0.0.1`.
    pub fn order_addrs_prefer_ipv4(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
        let mut ordered = addrs.to_vec();
        ordered.sort_by_key(|a| !a.is_ipv4());
        ordered
    }

    /// Probe a slice of resolved `SocketAddr`s in IPv4-first order (so `localhost:8420` tries
    /// `127.0.0.1` before `[::1]` and still falls back across both families).
    pub fn probe_health_addrs(
        addrs: &[SocketAddr],
        host_header: &str,
    ) -> HealthProbeResult {
        if host_header.is_empty()
            || host_header
                .chars()
                .any(|c| c == '\r' || c == '\n' || c == '\0' || c.is_control())
        {
            return (
                false,
                None,
                "Invalid host header (control characters rejected)".to_string(),
            );
        }
        if addrs.is_empty() {
            return (false, None, format!("Could not resolve {host_header}"));
        }

        const MAX_HEALTH_RESPONSE_BYTES: u64 = 64 * 1024;
        let ordered = order_addrs_prefer_ipv4(addrs);
        let mut last_err = format!("Daemon not listening on {host_header}");
        for sock in &ordered {
            // Loopback SYN-ACK completes in <1ms; keep connect/IO timeouts tight so a
            // closed port never stalls startup polling (especially on Windows).
            let (connect_timeout, io_timeout) = if sock.ip().is_loopback() {
                (Duration::from_millis(150), Duration::from_millis(400))
            } else {
                (Duration::from_millis(800), Duration::from_millis(1200))
            };
            let Ok(mut stream) = TcpStream::connect_timeout(sock, connect_timeout) else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(io_timeout));
            let _ = stream.set_write_timeout(Some(io_timeout));

            let req = format!(
                "GET /health HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_err() {
                last_err = format!("HTTP write failed while probing {host_header}");
                continue;
            }

            let mut buf = Vec::new();
            let _ = stream
                .take(MAX_HEALTH_RESPONSE_BYTES)
                .read_to_end(&mut buf);
            let text = String::from_utf8_lossy(&buf);
            let Some((headers, body)) = text.split_once("\r\n\r\n") else {
                last_err = format!("Incomplete HTTP response from {host_header}");
                continue;
            };
            let status_line = headers.lines().next().unwrap_or("");
            let is_http_200 = status_line.contains(" 200 ");
            if !is_http_200 {
                last_err = format!("Unexpected health status from {host_header}: {status_line}");
                continue;
            }
            let is_chunked = headers.lines().any(|line| {
                let lower = line.to_ascii_lowercase();
                lower.starts_with("transfer-encoding:") && lower.contains("chunked")
            });
            let decoded_body = if is_chunked {
                decode_chunked_body(body).unwrap_or_else(|| body.to_string())
            } else {
                body.to_string()
            };
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(decoded_body.trim()) {
                let ver = json
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let ok = json.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if ok {
                    return (
                        true,
                        ver.clone(),
                        format!(
                            "Healthy on {host_header}{}",
                            ver.as_deref()
                                .map(|v| format!(" (v{v})"))
                                .unwrap_or_default()
                        ),
                    );
                }
                return (
                    false,
                    ver,
                    format!("Health endpoint on {host_header} reported ok=false"),
                );
            }
            last_err = format!("Non-MetroDeck service listening on {host_header}");
        }

        (false, None, last_err)
    }

    /// Minimal HTTP/1.1 GET `/health` probe using pure `std::net::TcpStream` (no extra crate deps).
    /// Requires an HTTP 200 response with valid MetroDeck JSON (`{"ok": true, ...}`) so unrelated
    /// local listeners or half-dead sockets never produce false-positive "running" states.
    pub fn probe_health(bind_addr: &str) -> (bool, Option<String>, String) {
        let addr_clean = bind_addr
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/');
        if addr_clean.is_empty()
            || addr_clean
                .chars()
                .any(|c| c == '\r' || c == '\n' || c == '\0' || c.is_control())
        {
            return (
                false,
                None,
                "Invalid bind_addr (control characters rejected)".to_string(),
            );
        }
        let allow_nonloopback = allow_nonloopback_bind();
        let addrs: Vec<SocketAddr> = addr_clean
            .to_socket_addrs()
            .map(|iter| {
                iter.filter(|sock| allow_nonloopback || sock.ip().is_loopback())
                    .collect()
            })
            .unwrap_or_default();
        if addrs.is_empty() && !allow_nonloopback {
            return (
                false,
                None,
                format!("Refusing to probe non-loopback address {addr_clean}"),
            );
        }
        probe_health_addrs(&addrs, addr_clean)
    }

    #[cfg(target_os = "windows")]
    const WSL_DISTROS_CACHE_TTL: Duration = Duration::from_secs(60);

    #[cfg(target_os = "windows")]
    fn wsl_distros_cache() -> &'static Mutex<Option<(Instant, Vec<String>)>> {
        static CACHE: OnceLock<Mutex<Option<(Instant, Vec<String>)>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(None))
    }

    #[cfg(target_os = "windows")]
    fn is_wsl_enabled() -> bool {
        let mut cmd = Command::new(system32_exe("wsl.exe"));
        cmd.arg("--status");
        apply_no_window(&mut cmd);
        cmd.output().map(|o| o.status.success()).unwrap_or(false)
    }

    #[cfg(target_os = "windows")]
    fn query_wsl_distros_uncached() -> Vec<String> {
        if !is_wsl_enabled() {
            return Vec::new();
        }
        let mut cmd = Command::new(system32_exe("wsl.exe"));
        cmd.args(["-l", "-q"]);
        apply_no_window(&mut cmd);
        let Ok(out) = cmd.output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let decoded = decode_wsl_output(&out.stdout);
        decoded
            .lines()
            .map(|l| l.trim().trim_start_matches('\u{feff}').to_string())
            .filter(|l| {
                let lower = l.to_ascii_lowercase();
                !l.is_empty()
                    && !lower.starts_with("docker-desktop")
                    && !lower.contains("windows subsystem")
                    && !lower.contains("no installed distributions")
                    && !lower.contains("wsl --install")
                    && !lower.contains("error code")
                    && !l.contains(':')
            })
            .collect()
    }

    pub fn list_wsl_distros() -> Vec<String> {
        #[cfg(target_os = "windows")]
        {
            {
                let guard = wsl_distros_cache().lock().unwrap_or_else(|e| e.into_inner());
                if let Some((cached_at, distros)) = guard.as_ref() {
                    if cached_at.elapsed() < WSL_DISTROS_CACHE_TTL {
                        return distros.clone();
                    }
                }
            }
            let distros = query_wsl_distros_uncached();
            *wsl_distros_cache().lock().unwrap_or_else(|e| e.into_inner()) =
                Some((Instant::now(), distros.clone()));
            distros
        }
        #[cfg(not(target_os = "windows"))]
        {
            Vec::new()
        }
    }

    #[cfg(target_os = "windows")]
    fn decode_wsl_output(bytes: &[u8]) -> String {
        // wsl.exe outputs UTF-16LE on Windows.
        if bytes.len() >= 2 && bytes.iter().skip(1).step_by(2).any(|&b| b == 0) {
            let u16s: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&u16s)
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    fn shell_single_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    fn default_native_db_path() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                return Some(PathBuf::from(local).join("MetroDeck").join("metrodeck.db"));
            }
        }
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                return Some(PathBuf::from(xdg).join("metrodeck").join("metrodeck.db"));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return Some(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("metrodeck")
                    .join("metrodeck.db"),
            );
        }
        None
    }

    // ------------------------------------------------------------------------
    // App-managed daemon: data dir, bundled sidecar, installed copy, logs
    // ------------------------------------------------------------------------

    pub const DAEMON_EXE: &str = if cfg!(target_os = "windows") {
        "metrodeck-daemon.exe"
    } else {
        "metrodeck-daemon"
    };

    /// Root for everything the app-managed daemon owns. Same folder as the default DB
    /// (`~/.local/share/metrodeck` on macOS/Linux) so existing installs keep their data.
    pub fn data_dir() -> Option<PathBuf> {
        default_native_db_path().and_then(|db| db.parent().map(|p| p.to_path_buf()))
    }

    const DAEMON_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

    /// Rotate `daemon.log` to `daemon.log.prev` on startup when it exceeds `max_bytes` so repeated
    /// transient errors cannot grow the local log file without bound.
    pub fn rotate_daemon_log_if_oversized(path: &std::path::Path, max_bytes: u64) {
        let Ok(meta) = fs::metadata(path) else {
            return;
        };
        if meta.len() <= max_bytes {
            return;
        }
        let mut prev_name = path.as_os_str().to_os_string();
        prev_name.push(".prev");
        let prev_path = PathBuf::from(prev_name);
        let _ = fs::remove_file(&prev_path);
        if fs::rename(path, &prev_path).is_err() {
            // On Windows, if another handle still holds the log file open, truncate in place.
            let _ = fs::OpenOptions::new().write(true).truncate(true).open(path);
        }
    }

    pub fn log_path() -> Option<PathBuf> {
        data_dir().map(|d| d.join("logs").join("daemon.log"))
    }

    /// Writable location the app installs the daemon to. The daemon's self-updater
    /// replaces this file in place, which must never happen inside a signed app bundle.
    pub fn installed_binary_path() -> Option<PathBuf> {
        data_dir().map(|d| d.join("bin").join(DAEMON_EXE))
    }

    /// Daemon shipped inside the app (Tauri `externalBin` sidecar or Windows installer sibling).
    pub fn bundled_binary_path() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        let direct = dir.join(DAEMON_EXE);
        if direct.exists() {
            return Some(direct);
        }
        let sidecar_names: &[&str] = if cfg!(target_os = "windows") {
            &[
                "metrodeck-daemon.exe",
                "metrodeck-daemon-x86_64-pc-windows-msvc.exe",
                "metrodeck-daemon-aarch64-pc-windows-msvc.exe",
            ]
        } else if cfg!(target_os = "macos") {
            &[
                "metrodeck-daemon",
                "metrodeck-daemon-aarch64-apple-darwin",
                "metrodeck-daemon-x86_64-apple-darwin",
            ]
        } else {
            &[
                "metrodeck-daemon",
                "metrodeck-daemon-x86_64-unknown-linux-gnu",
                "metrodeck-daemon-aarch64-unknown-linux-gnu",
            ]
        };
        for name in sidecar_names {
            let cand = dir.join(name);
            if cand.exists() {
                return Some(cand);
            }
            let nested = dir.join("binaries").join(name);
            if nested.exists() {
                return Some(nested);
            }
        }
        None
    }

    /// Parses `metrodeck-daemon 0.2.2 (sha branch …)` into `0.2.2`.
    pub fn parse_version_output(text: &str) -> Option<String> {
        let token = text.split_whitespace().nth(1)?;
        let ver = token.trim_start_matches('v');
        ver.chars()
            .next()
            .filter(|c| c.is_ascii_digit())
            .map(|_| ver.to_string())
    }

    /// Numeric `major.minor.patch` comparison; prerelease suffixes are ignored.
    pub fn version_newer(candidate: &str, current: &str) -> bool {
        fn parts(v: &str) -> (u64, u64, u64) {
            let core = v.split(['-', '+']).next().unwrap_or("");
            let mut it = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
            (
                it.next().unwrap_or(0),
                it.next().unwrap_or(0),
                it.next().unwrap_or(0),
            )
        }
        parts(candidate) > parts(current)
    }

    fn native_version(bin: &PathBuf) -> Option<String> {
        let mut cmd = Command::new(bin);
        cmd.arg("--version");
        apply_no_window(&mut cmd);
        let out = cmd.output().ok()?;
        parse_version_output(&String::from_utf8_lossy(&out.stdout))
    }

    /// Copies a bundled daemon binary to `target` when `target` is missing or older than `bundled`.
    /// Extracted for direct unit testing across all OSes.
    pub fn install_or_upgrade_paths(
        bundled: &std::path::Path,
        target: &std::path::Path,
    ) -> Result<DaemonInstallResult, String> {
        if let (Ok(cb), Ok(ct)) = (fs::canonicalize(bundled), fs::canonicalize(target)) {
            if cb == ct {
                let ver = native_version(&target.to_path_buf());
                return Ok(DaemonInstallResult {
                    action: "up_to_date".into(),
                    binary_path: Some(target.to_string_lossy().into()),
                    version: ver.clone(),
                    detail: format!(
                        "MetroDeck Core {} already installed",
                        ver.as_deref().unwrap_or("")
                    ),
                });
            }
        }

        install_from(&bundled, &target)
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub(super) struct FileFingerprint {
        len: u64,
        mtime_secs: u64,
        mtime_nanos: u32,
        #[serde(default)]
        ino: Option<u64>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub(super) struct InstallStamp {
        pub(super) bundled: FileFingerprint,
        pub(super) target: FileFingerprint,
        pub(super) installed_version: Option<String>,
    }

    pub(super) fn file_fingerprint(path: &std::path::Path) -> Option<FileFingerprint> {
        let meta = fs::metadata(path).ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::MetadataExt;
            Some(meta.ino())
        };
        #[cfg(not(unix))]
        let ino = None;
        Some(FileFingerprint {
            len: meta.len(),
            mtime_secs: modified.as_secs(),
            mtime_nanos: modified.subsec_nanos(),
            ino,
        })
    }

    pub(super) fn install_stamp_path(target: &std::path::Path) -> PathBuf {
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(DAEMON_EXE);
        target.with_file_name(format!(".{name}.install-stamp.json"))
    }

    pub(super) fn read_install_stamp(target: &std::path::Path) -> Option<InstallStamp> {
        let raw = fs::read_to_string(install_stamp_path(target)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub(super) fn write_install_stamp(
        target: &std::path::Path,
        bundled_fp: FileFingerprint,
        target_fp: FileFingerprint,
        installed_version: Option<String>,
    ) {
        let stamp = InstallStamp {
            bundled: bundled_fp,
            target: target_fp,
            installed_version,
        };
        if let Ok(body) = serde_json::to_string(&stamp) {
            let _ = fs::write(install_stamp_path(target), body);
        }
    }

    /// Installs `bundled` at `target` when missing or older. Never downgrades. Pure apart from
    /// the filesystem, so it is unit-tested with fake daemons.
    pub fn install_from(bundled: &std::path::Path, target: &std::path::Path) -> Result<DaemonInstallResult, String> {
        let bundled = bundled.to_path_buf();
        let target = target.to_path_buf();

        // Fast path: if both bundled and installed binaries match the last verified
        // (size, mtime[, inode]) stamp, skip spawning `<binary> --version` twice (which
        // triggers 1-3s Windows Defender scans on every boot).
        let bundled_fp = file_fingerprint(&bundled);
        let existing_target_fp = file_fingerprint(&target);
        if let (Some(bfp), Some(tfp)) = (&bundled_fp, &existing_target_fp) {
            if let Some(stamp) = read_install_stamp(&target) {
                if stamp.bundled == *bfp
                    && stamp.target == *tfp
                    && stamp.installed_version.is_some()
                {
                    return Ok(DaemonInstallResult {
                        action: "up_to_date".into(),
                        binary_path: Some(target.to_string_lossy().into()),
                        version: stamp.installed_version.clone(),
                        detail: format!(
                            "MetroDeck Core {} already installed",
                            stamp.installed_version.as_deref().unwrap_or("")
                        ),
                    });
                }
            }
        }

        let bundled_ver = native_version(&bundled);
        let installed_ver = if target.exists() { native_version(&target) } else { None };
        let needs_copy = match (&installed_ver, &bundled_ver) {
            (None, _) => true,
            (Some(inst), Some(bund)) => version_newer(bund, inst),
            (Some(_), None) => false,
        };
        if !needs_copy {
            if let (Some(bfp), Some(tfp)) = (bundled_fp, existing_target_fp) {
                write_install_stamp(&target, bfp, tfp, installed_ver.clone());
            }
            return Ok(DaemonInstallResult {
                action: "up_to_date".into(),
                binary_path: Some(target.to_string_lossy().into()),
                version: installed_ver.clone(),
                detail: format!(
                    "MetroDeck Core {} already installed",
                    installed_ver.as_deref().unwrap_or("")
                ),
            });
        }

        let dir = target.parent().ok_or("invalid install path")?;
        fs::create_dir_all(dir).map_err(|e| format!("create {} failed: {e}", dir.display()))?;
        let staged = dir.join(format!("{DAEMON_EXE}.installing"));
        fs::copy(&bundled, &staged)
            .map_err(|e| format!("copy bundled daemon to {} failed: {e}", staged.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod daemon failed: {e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            // The copy inherits the download quarantine flag from the app bundle. The user
            // already approved the app, so clear it on our own copy of the daemon.
            let _ = Command::new("/usr/bin/xattr")
                .args(["-d", "com.apple.quarantine"])
                .arg(&staged)
                .output();
        }
        // Windows can't replace a running exe but can rename it: move the current one to
        // `.prev` first (main). If the swap still fails while a Core exists, keep it and
        // upgrade on next start instead of failing setup.
        #[cfg(target_os = "windows")]
        let prev = target.with_file_name(format!("{DAEMON_EXE}.prev"));
        #[cfg(target_os = "windows")]
        if target.exists() {
            let _ = fs::remove_file(&prev);
            let _ = fs::rename(&target, &prev);
        }
        if let Err(e) = fs::rename(&staged, &target) {
            let _ = fs::remove_file(&staged);
            #[cfg(target_os = "windows")]
            if !target.exists() {
                let _ = fs::rename(&prev, &target);
            }
            if target.exists() {
                return Ok(DaemonInstallResult {
                    action: "upgrade_pending".into(),
                    binary_path: Some(target.to_string_lossy().into()),
                    version: installed_ver,
                    detail: format!("Core is in use; upgrade to {} applies on next start", bundled_ver.unwrap_or_default()),
                });
            }
            return Err(format!("install daemon to {} failed: {e}", target.display()));
        }

        if let (Some(bfp), Some(tfp)) = (bundled_fp, file_fingerprint(&target)) {
            write_install_stamp(&target, bfp, tfp, bundled_ver.clone());
        }

        let upgraded = installed_ver.is_some();
        Ok(DaemonInstallResult {
            action: if upgraded { "upgraded" } else { "installed" }.into(),
            binary_path: Some(target.to_string_lossy().into()),
            version: bundled_ver.clone(),
            detail: if upgraded {
                format!(
                    "Upgraded MetroDeck Core {} to {}",
                    installed_ver.unwrap_or_default(),
                    bundled_ver.unwrap_or_default()
                )
            } else {
                format!("Installed MetroDeck Core {}", bundled_ver.unwrap_or_default())
            },
        })
    }

    /// Copies the bundled daemon to the writable install location when it is missing or
    /// older than the bundled one (e.g. after the user installs a newer installer/DMG).
    pub fn install_or_upgrade(cfg: &DaemonSupervisorConfig) -> Result<DaemonInstallResult, String> {
        if cfg
            .custom_binary_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
        {
            return Ok(DaemonInstallResult {
                action: "custom".into(),
                binary_path: cfg.custom_binary_path.clone(),
                version: None,
                detail: "Using custom daemon binary path".into(),
            });
        }
        // On Windows with WSL2 backend, honor an already-installed Linux daemon inside WSL2
        // so the setup gate never fails with "no_bundle" when WSL2 Core is present.
        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            if let Some(wsl_bin) = detect_wsl_binary(cfg) {
                let ver = read_binary_version(cfg, &wsl_bin);
                return Ok(DaemonInstallResult {
                    action: "up_to_date".into(),
                    binary_path: Some(wsl_bin.clone()),
                    version: ver.clone(),
                    detail: format!(
                        "Using WSL2 MetroDeck Core{} ({wsl_bin})",
                        ver.as_deref().map(|v| format!(" v{v}")).unwrap_or_default()
                    ),
                });
            }
        }
        let (Some(bundled), Some(target)) = (bundled_binary_path(), installed_binary_path()) else {
            let existing = detect_binary(cfg);
            let ver = existing.as_deref().and_then(|p| read_binary_version(cfg, p));
            return Ok(DaemonInstallResult {
                action: "no_bundle".into(),
                version: ver,
                detail: match &existing {
                    Some(p) => format!("Using existing daemon at {p}"),
                    None => "No bundled daemon in this build and none installed".into(),
                },
                binary_path: existing,
            });
        };

        install_or_upgrade_paths(&bundled, &target)
    }

    /// PID of the daemon this app process spawned (stopped again when the app quits).
    fn owned_pid() -> &'static Mutex<Option<u32>> {
        static PID: OnceLock<Mutex<Option<u32>>> = OnceLock::new();
        PID.get_or_init(|| Mutex::new(None))
    }

    /// Daemon arguments shared by app-spawned and Host mode (launchd/systemd) daemons.
    pub fn daemon_args(cfg: &DaemonSupervisorConfig, bind: &str) -> Vec<String> {
        let mut args = vec!["--bind".to_string(), bind.to_string()];
        let db = cfg
            .db_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(default_native_db_path);
        if let Some(db) = db {
            if let Some(parent) = db.parent() {
                let _ = fs::create_dir_all(parent);
            }
            args.push("--db".into());
            args.push(db.to_string_lossy().into());
        }
        // Without these the daemon resolves `data/credentials` against its working
        // directory, which is `/` for an app opened from Finder.
        if let Some(dir) = data_dir() {
            for (flag, sub) in [("--credentials-dir", "credentials"), ("--workspaces-dir", "workspaces")] {
                let path = dir.join(sub);
                let _ = fs::create_dir_all(&path);
                args.push(flag.into());
                args.push(path.to_string_lossy().into());
            }
        }
        args
    }

    fn effective_bind(cfg: &DaemonSupervisorConfig) -> String {
        let b = cfg.bind_addr.trim();
        if b.is_empty() { "127.0.0.1:8420".into() } else { b.into() }
    }

    /// Stops the daemon this app started, unless Host mode is on. Called when the app quits.
    pub fn shutdown_owned_daemon() {
        let cfg = load_config_fast();
        if cfg.host_mode {
            return;
        }
        stop_app_managed(&cfg);
    }

    /// Stops the daemon the app manages: the PID it spawned, plus any process running the
    /// installed copy (the self-updater restarts the daemon under a new PID). Never touches
    /// unrelated daemons the user started from elsewhere.
    pub fn stop_app_managed(_cfg: &DaemonSupervisorConfig) {
        let pid = owned_pid().lock().unwrap_or_else(|e| e.into_inner()).take();
        #[cfg(unix)]
        {
            if let Some(pid) = pid {
                let kill_bin = resolve_unix_bin(&["/bin/kill", "/usr/bin/kill"], "kill");
                let _ = Command::new(kill_bin).arg(pid.to_string()).output();
            }
            let pkill_bin = resolve_unix_bin(&["/usr/bin/pkill", "/bin/pkill"], "pkill");
            if let Some(bin) = installed_binary_path() {
                let _ = Command::new(&pkill_bin)
                    .args(["-f", &format!("^{}( |$)", regex_escape(&bin.to_string_lossy()))])
                    .output();
            }
            if let Some(bundled) = bundled_binary_path() {
                let _ = Command::new(&pkill_bin)
                    .args(["-f", &format!("^{}( |$)", regex_escape(&bundled.to_string_lossy()))])
                    .output();
            }
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(pid) = pid {
                let mut cmd = Command::new(system32_exe("taskkill.exe"));
                cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
                apply_no_window(&mut cmd);
                let _ = cmd.output();
            }
            // The self-updater restarts Core under a new PID: also stop by executable path.
            // Pass the path via environment variable to a static script (zero PowerShell interpolation).
            const STOP_BY_EXE_SCRIPT: &str = "$t = $env:METRODECK_TARGET_EXE; if ($t) { Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.Equals($t, [System.StringComparison]::OrdinalIgnoreCase) } | Invoke-CimMethod -MethodName Terminate | Out-Null }";
            for path in [installed_binary_path(), bundled_binary_path()].into_iter().flatten() {
                let mut cmd = Command::new(system32_exe(r"WindowsPowerShell\v1.0\powershell.exe"));
                cmd.env("METRODECK_TARGET_EXE", path.as_os_str());
                cmd.args(["-NoProfile", "-NonInteractive", "-Command", STOP_BY_EXE_SCRIPT]);
                apply_no_window(&mut cmd);
                let _ = cmd.output();
            }
        }
    }

    #[cfg(unix)]
    fn regex_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if "\\.^$|?*+()[]{}".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }

    // ------------------------------------------------------------------------
    // Host mode: OS-managed daemon that starts at login and survives app quit
    // ------------------------------------------------------------------------

    pub const HOST_MODE_SUPPORTED: bool =
        cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows"));
    #[cfg(target_os = "macos")]
    const LAUNCH_AGENT_LABEL: &str = "dev.metrodeck.daemon";
    #[cfg(target_os = "linux")]
    const SYSTEMD_UNIT: &str = "metrodeck-daemon.service";
    /// Must match `HOST_MODE_TASK` in ui/win-installer (its uninstaller removes this task).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub const WINDOWS_TASK: &str = "MetroDeck\\Core";

    #[cfg(target_os = "macos")]
    fn launch_agent_path() -> Option<PathBuf> {
        let home = std::env::var("HOME").ok()?;
        Some(
            PathBuf::from(home)
                .join("Library/LaunchAgents")
                .join(format!("{LAUNCH_AGENT_LABEL}.plist")),
        )
    }

    #[cfg(target_os = "macos")]
    fn gui_domain() -> String {
        let uid = Command::new("/usr/bin/id")
            .arg("-u")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        format!("gui/{uid}")
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    /// LaunchAgent for macOS Host mode. Invariants (unit-tested): starts at login, is
    /// restarted by launchd only after a crash (a clean exit, e.g. the self-updater handing
    /// over to the new binary, is left alone), and the updater's restart helper survives.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn launch_agent_plist(label: &str, bin: &str, args: &[String], wd: &str, log: &str) -> String {
        let mut prog = format!("    <string>{}</string>\n", xml_escape(bin));
        for a in args {
            prog.push_str(&format!("    <string>{}</string>\n", xml_escape(a)));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{prog}  </array>
  <key>WorkingDirectory</key>
  <string>{wd}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>AbandonProcessGroup</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
            label = xml_escape(label),
            wd = xml_escape(wd),
            log = xml_escape(log),
        )
    }

    /// Validated systemd user unit generator for Linux Host mode (rejects CR/LF/NUL injection).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn try_systemd_unit(bin: &str, args: &[String], wd: &str, log: &str) -> Result<String, String> {
        reject_control_chars("bin", bin)?;
        reject_control_chars("wd", wd)?;
        reject_control_chars("log", log)?;
        for a in args {
            reject_control_chars("arg", a)?;
        }
        let escape_systemd = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
                .replace('$', "$$")
        };
        let quote = |s: &str| format!("\"{}\"", escape_systemd(s));
        let exec = std::iter::once(quote(bin))
            .chain(args.iter().map(|a| quote(a)))
            .collect::<Vec<_>>()
            .join(" ");
        let wd_quoted = quote(wd);
        let log_quoted = quote(log);
        Ok(format!(
            "[Unit]\nDescription=MetroDeck Core (Host mode)\nAfter=network-online.target\n\n\
             [Service]\nExecStart={exec}\nWorkingDirectory={wd_quoted}\nRestart=on-failure\n\
             KillMode=process\nTimeoutStopSec=10s\nCPUWeight=500\nIOWeight=500\nMemoryLow=256M\n\
             StandardOutput=append:{log_quoted}\nStandardError=append:{log_quoted}\n\n\
             [Install]\nWantedBy=default.target\n"
        ))
    }

    /// systemd user unit for Linux Host mode (same invariants as the LaunchAgent).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn systemd_unit(bin: &str, args: &[String], wd: &str, log: &str) -> String {
        try_systemd_unit(bin, args, wd, log)
            .expect("systemd_unit inputs must not contain CR/LF/NUL")
    }

    pub fn install_host_service(cfg: &DaemonSupervisorConfig) -> Result<String, String> {
        if let Some(custom) = cfg.custom_binary_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            validate_custom_binary_path(custom)?;
        }
        let bind = effective_bind(cfg);
        reject_control_chars("bind_addr", &bind)?;
        if let Some(db) = cfg.db_path.as_deref() {
            reject_control_chars("db_path", db)?;
        }
        let bin = installed_binary_path()
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string())
            .or_else(|| detect_native_binary(cfg))
            .ok_or("No MetroDeck Core binary installed to run in Host mode")?;
        if !path_has_allowed_daemon_filename(&bin) {
            return Err(format!("Refusing to register non-daemon binary as Host mode service: {bin}"));
        }
        reject_control_chars("bin", &bin)?;
        let args = daemon_args(cfg, &bind);
        let dir = data_dir().ok_or("Cannot resolve MetroDeck data directory")?;
        let log = log_path().ok_or("Cannot resolve log path")?;
        reject_control_chars("wd", &dir.to_string_lossy())?;
        reject_control_chars("log", &log.to_string_lossy())?;
        if let Some(parent) = log.parent() {
            let _ = fs::create_dir_all(parent);
        }

        #[cfg(target_os = "macos")]
        {
            let plist = launch_agent_path().ok_or("Cannot resolve ~/Library/LaunchAgents")?;
            if let Some(parent) = plist.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create LaunchAgents failed: {e}"))?;
            }
            let body = launch_agent_plist(
                LAUNCH_AGENT_LABEL,
                &bin,
                &args,
                &dir.to_string_lossy(),
                &log.to_string_lossy(),
            );
            fs::write(&plist, body).map_err(|e| format!("write LaunchAgent failed: {e}"))?;
            // Hand the daemon over to launchd: stop our child, then (re)load the agent.
            stop_app_managed(cfg);
            thread::sleep(Duration::from_millis(400));
            let domain = gui_domain();
            let _ = Command::new("/bin/launchctl")
                .args(["bootout", &format!("{domain}/{LAUNCH_AGENT_LABEL}")])
                .output();
            let out = Command::new("/bin/launchctl")
                .args(["bootstrap", &domain])
                .arg(&plist)
                .output()
                .map_err(|e| format!("launchctl bootstrap failed: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "launchctl bootstrap failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            return Ok("Host mode on: MetroDeck Core starts at login and keeps running".into());
        }

        #[cfg(target_os = "linux")]
        {
            let home = std::env::var("HOME").map_err(|_| "HOME not set".to_string())?;
            let unit_dir = PathBuf::from(home).join(".config/systemd/user");
            fs::create_dir_all(&unit_dir).map_err(|e| format!("create systemd dir failed: {e}"))?;
            let body = try_systemd_unit(&bin, &args, &dir.to_string_lossy(), &log.to_string_lossy())?;
            fs::write(unit_dir.join(SYSTEMD_UNIT), body)
                .map_err(|e| format!("write systemd unit failed: {e}"))?;
            stop_app_managed(cfg);
            thread::sleep(Duration::from_millis(400));
            let systemctl_bin = resolve_unix_bin(&["/usr/bin/systemctl", "/bin/systemctl"], "systemctl");
            let _ = Command::new(&systemctl_bin).args(["--user", "daemon-reload"]).output();
            let out = Command::new(&systemctl_bin)
                .args(["--user", "enable", "--now", SYSTEMD_UNIT])
                .output()
                .map_err(|e| format!("systemctl failed: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "systemctl --user enable failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            return Ok("Host mode on: MetroDeck Core starts at login and keeps running".into());
        }

        #[cfg(target_os = "windows")]
        {
            // Per-user Task Scheduler task: starts at logon, restarts on failure, no console.
            let _ = &log; // Task Scheduler can't redirect stdout; Core keeps its own state in dir.
            let xml = try_windows_task_xml(&bin, &args, &dir.to_string_lossy())?;
            let xml_path = dir.join("host-mode-task.xml");
            // schtasks /XML expects UTF-16 LE with a BOM.
            let mut bytes = vec![0xFF, 0xFE];
            for unit in xml.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            fs::write(&xml_path, bytes).map_err(|e| format!("write task XML failed: {e}"))?;
            stop_app_managed(cfg);
            thread::sleep(Duration::from_millis(400));
            let mut create = Command::new(system32_exe("schtasks.exe"));
            create.args(["/Create", "/TN", WINDOWS_TASK, "/XML"]).arg(&xml_path).arg("/F");
            apply_no_window(&mut create);
            let out = create.output().map_err(|e| format!("schtasks failed: {e}"))?;
            let _ = fs::remove_file(&xml_path);
            if !out.status.success() {
                return Err(format!(
                    "schtasks /Create failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let mut run = Command::new(system32_exe("schtasks.exe"));
            run.args(["/Run", "/TN", WINDOWS_TASK]);
            apply_no_window(&mut run);
            let _ = run.output();
            return Ok("Host mode on: MetroDeck Core starts at login and keeps running".into());
        }

        #[allow(unreachable_code)]
        {
            let _ = (bin, args, dir, log);
            Err("Host mode isn't available on this OS yet".into())
        }
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    fn quote_windows_arg(a: &str) -> String {
        if !a.is_empty() && !a.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
            return a.to_string();
        }
        let mut out = String::with_capacity(a.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in a.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            } else {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
        out
    }

    /// Validated Task Scheduler definition for Windows Host mode (rejects CR/LF/NUL & escapes quotes).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn try_windows_task_xml(
        bin: &str,
        args: &[String],
        working_dir: &str,
    ) -> Result<String, String> {
        reject_control_chars("bin", bin)?;
        reject_control_chars("working_dir", working_dir)?;
        for a in args {
            reject_control_chars("arg", a)?;
        }
        fn esc(s: &str) -> String {
            s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
        }
        let arguments = args
            .iter()
            .map(|a| quote_windows_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>MetroDeck Core (Host mode)</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Hidden>true</Hidden>
    <RestartOnFailure><Interval>PT1M</Interval><Count>999</Count></RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{}</Command><Arguments>{}</Arguments><WorkingDirectory>{}</WorkingDirectory></Exec>
  </Actions>
</Task>
"#,
            esc(bin),
            esc(&arguments),
            esc(working_dir)
        ))
    }

    /// Task Scheduler definition for Windows Host mode (pure, unit-tested).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn windows_task_xml(bin: &str, args: &[String], working_dir: &str) -> String {
        try_windows_task_xml(bin, args, working_dir)
            .expect("windows_task_xml inputs must not contain CR/LF/NUL")
    }

    pub fn remove_host_service() {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("/bin/launchctl")
                .args(["bootout", &format!("{}/{LAUNCH_AGENT_LABEL}", gui_domain())])
                .output();
            if let Some(p) = launch_agent_path() {
                let _ = fs::remove_file(p);
            }
        }
        #[cfg(target_os = "linux")]
        {
            let systemctl_bin = resolve_unix_bin(&["/usr/bin/systemctl", "/bin/systemctl"], "systemctl");
            let _ = Command::new(systemctl_bin)
                .args(["--user", "disable", "--now", SYSTEMD_UNIT])
                .output();
            if let Ok(home) = std::env::var("HOME") {
                let _ = fs::remove_file(PathBuf::from(home).join(".config/systemd/user").join(SYSTEMD_UNIT));
            }
        }
        #[cfg(target_os = "windows")]
        {
            for args in [["/End", "/TN", WINDOWS_TASK, ""], ["/Delete", "/TN", WINDOWS_TASK, "/F"]] {
                let mut cmd = Command::new(system32_exe("schtasks.exe"));
                cmd.args(args.iter().filter(|a| !a.is_empty()));
                apply_no_window(&mut cmd);
                let _ = cmd.output();
            }
            stop_app_managed(&load_config());
        }
    }

    /// Asks the OS service manager to (re)start the Host mode daemon.
    fn kick_host_service() -> bool {
        #[cfg(target_os = "macos")]
        {
            return Command::new("/bin/launchctl")
                .args(["kickstart", "-k", &format!("{}/{LAUNCH_AGENT_LABEL}", gui_domain())])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        }
        #[cfg(target_os = "linux")]
        {
            let systemctl_bin = resolve_unix_bin(&["/usr/bin/systemctl", "/bin/systemctl"], "systemctl");
            return Command::new(systemctl_bin)
                .args(["--user", "restart", SYSTEMD_UNIT])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        }
        #[cfg(target_os = "windows")]
        {
            let mut end_cmd = Command::new(system32_exe("schtasks.exe"));
            end_cmd.args(["/End", "/TN", WINDOWS_TASK]);
            apply_no_window(&mut end_cmd);
            let _ = end_cmd.output();
            stop_app_managed(&load_config_fast());
            thread::sleep(Duration::from_millis(300));
            let mut cmd = Command::new(system32_exe("schtasks.exe"));
            cmd.args(["/Run", "/TN", WINDOWS_TASK]);
            apply_no_window(&mut cmd);
            return cmd.output().map(|o| o.status.success()).unwrap_or(false);
        }
        #[allow(unreachable_code)]
        false
    }

    pub fn set_host_mode(enabled: bool) -> Result<DaemonSupervisorStatus, String> {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        if enabled && !HOST_MODE_SUPPORTED {
            return Err("Host mode isn't available on this OS yet".into());
        }
        let mut cfg = load_config();
        let (action, health) = if enabled {
            install_or_upgrade(&cfg)?;
            let msg = install_host_service(&cfg)?;
            cfg.host_mode = true;
            save_config(&cfg)?;
            let health = wait_for_health(&cfg.bind_addr, DEFAULT_HEALTH_WAIT);
            (msg, health)
        } else {
            remove_host_service();
            cfg.host_mode = false;
            save_config(&cfg)?;
            thread::sleep(Duration::from_millis(400));
            // The app is still open, so keep Core running as an app-owned process.
            let (action_desc, health) = spawn_and_wait_with_fallback(&cfg, DEFAULT_HEALTH_WAIT)?;
            (
                format!("Host mode off: Core now stops when MetroDeck quits ({action_desc})"),
                Some(health),
            )
        };
        Ok(build_status(cfg, Some(action), false, health))
    }

    /// Stops the daemon (tray "Stop Core"). In Host mode this unloads the service for the
    /// current session; it starts again at next login.
    pub fn stop_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        if cfg.host_mode {
            #[cfg(target_os = "macos")]
            {
                let _ = Command::new("/bin/launchctl")
                    .args(["bootout", &format!("{}/{LAUNCH_AGENT_LABEL}", gui_domain())])
                    .output();
            }
            #[cfg(target_os = "linux")]
            {
                let systemctl_bin = resolve_unix_bin(&["/usr/bin/systemctl", "/bin/systemctl"], "systemctl");
                let _ = Command::new(systemctl_bin).args(["--user", "stop", SYSTEMD_UNIT]).output();
            }
            #[cfg(target_os = "windows")]
            {
                let mut cmd = Command::new(system32_exe("schtasks.exe"));
                cmd.args(["/End", "/TN", WINDOWS_TASK]);
                apply_no_window(&mut cmd);
                let _ = cmd.output();
                stop_app_managed(&cfg);
            }
        } else {
            stop_app_managed(&cfg);
        }
        thread::sleep(Duration::from_millis(500));
        Ok(build_status(cfg, Some("Stopped MetroDeck Core".into()), false, None))
    }

    /// Opt-in end-to-end check of Host mode on macOS (real launchd, throwaway HOME/port):
    /// MD_E2E_HOME=<tmp> MD_E2E_DAEMON=<metrodeck-daemon> cargo test host_mode_e2e -- --ignored
    #[cfg(all(test, target_os = "macos"))]
    mod host_mode_e2e {
        use super::*;

        #[test]
        #[ignore]
        fn launch_agent_runs_restarts_and_unloads_daemon() {
            let home = std::env::var("MD_E2E_HOME").expect("set MD_E2E_HOME to a temp dir");
            let daemon = std::env::var("MD_E2E_DAEMON").expect("set MD_E2E_DAEMON to a daemon binary");
            std::env::set_var("HOME", &home);
            std::env::remove_var("XDG_DATA_HOME");

            let bin = installed_binary_path().unwrap();
            fs::create_dir_all(bin.parent().unwrap()).unwrap();
            fs::copy(&daemon, &bin).unwrap();
            let cfg = DaemonSupervisorConfig {
                bind_addr: "127.0.0.1:8434".into(),
                ..DaemonSupervisorConfig::default()
            };

            install_host_service(&cfg).expect("install LaunchAgent");
            let plist = launch_agent_path().unwrap();
            assert!(plist.exists(), "plist written");
            assert!(
                wait_for_health(&cfg.bind_addr, Duration::from_secs(15)).is_some(),
                "launchd-started daemon became healthy"
            );

            // A crash (non-zero exit) must be restarted by launchd (KeepAlive SuccessfulExit=false).
            let pattern = format!("^{}( |$)", regex_escape(&bin.to_string_lossy()));
            let _ = Command::new("/usr/bin/pkill").args(["-9", "-f", &pattern]).output();
            thread::sleep(Duration::from_millis(1500));
            assert!(
                wait_for_health(&cfg.bind_addr, Duration::from_secs(15)).is_some(),
                "launchd restarted the daemon after a crash"
            );

            remove_host_service();
            thread::sleep(Duration::from_millis(1500));
            assert!(!probe_health(&cfg.bind_addr).0, "daemon stopped after Host mode off");
            assert!(!plist.exists(), "plist removed");
            assert!(log_path().unwrap().exists(), "daemon log written");
        }
    }

    fn detect_native_binary(cfg: &DaemonSupervisorConfig) -> Option<String> {
        if let Some(custom) = cfg.custom_binary_path.as_deref() {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                if let Ok(validated) = validate_custom_binary_path(trimmed) {
                    return Some(validated);
                }
            }
        }
        // Prefer the app-managed install, then the bundled sidecar, then legacy locations.
        if let Some(installed) = installed_binary_path().filter(|p| p.exists()) {
            return Some(installed.to_string_lossy().to_string());
        }
        if let Some(bundled) = bundled_binary_path() {
            return Some(bundled.to_string_lossy().to_string());
        }
        let exe_names: &[&str] = if cfg!(target_os = "windows") {
            &[
                "metrodeck-daemon.exe",
                "metrodeck-daemon-x86_64-pc-windows-msvc.exe",
                "metrodeck-daemon-aarch64-pc-windows-msvc.exe",
            ]
        } else if cfg!(target_os = "macos") {
            &[
                "metrodeck-daemon",
                "metrodeck-daemon-aarch64-apple-darwin",
                "metrodeck-daemon-x86_64-apple-darwin",
            ]
        } else {
            &[
                "metrodeck-daemon",
                "metrodeck-daemon-x86_64-unknown-linux-gnu",
                "metrodeck-daemon-aarch64-unknown-linux-gnu",
            ]
        };
        let mut candidates: Vec<PathBuf> = Vec::new();
        for exe_name in exe_names {
            if let Ok(cur) = std::env::current_exe() {
                if let Some(dir) = cur.parent() {
                    candidates.push(dir.join(exe_name));
                    candidates.push(dir.join("binaries").join(exe_name));
                }
            }
            if cfg!(target_os = "windows") {
                if let Ok(local) = std::env::var("LOCALAPPDATA") {
                    candidates.push(PathBuf::from(&local).join("MetroDeck").join(exe_name));
                    candidates.push(PathBuf::from(&local).join("metrodeck").join(exe_name));
                }
            } else {
                if let Ok(home) = std::env::var("HOME") {
                    candidates.push(PathBuf::from(&home).join(".local/bin").join(exe_name));
                }
                candidates.push(PathBuf::from("/usr/local/bin").join(exe_name));
                if cfg!(target_os = "macos") {
                    candidates.push(PathBuf::from("/opt/homebrew/bin").join(exe_name));
                }
            }
        }

        for cand in candidates {
            if cand.exists() {
                return Some(cand.to_string_lossy().to_string());
            }
        }
        None
    }

    /// Shell snippet executed inside WSL2 to locate an installed `metrodeck-daemon` binary.
    pub fn wsl_binary_discovery_script() -> &'static str {
        r#"for p in "$HOME/.local/bin/metrodeck-daemon" "$HOME/.local/share/metrodeck/bin/metrodeck-daemon" "$HOME/.cargo/bin/metrodeck-daemon" "/usr/local/bin/metrodeck-daemon"; do if [ -x "$p" ]; then echo "$p"; exit 0; fi; done; command -v metrodeck-daemon 2>/dev/null || true"#
    }

    /// Shell snippet executed inside WSL2 to verify a custom daemon binary before spawning:
    /// rejects symlinks, non-regular/non-executable files, world-writable files or parent
    /// directories, resolved paths inside temporary directories, and non-ELF payloads.
    pub fn build_wsl_binary_verify_script(bin: &str) -> String {
        let q = shell_single_quote(bin);
        format!(
            r#"p={q}; test ! -L "$p" || {{ echo "WSL custom_binary_path must not be a symlink" >&2; exit 11; }}; test -f "$p" || {{ echo "WSL custom_binary_path is not a regular file" >&2; exit 12; }}; test -x "$p" || {{ echo "WSL custom_binary_path is not executable" >&2; exit 13; }}; rp="$(readlink -f "$p" 2>/dev/null || true)"; case "$rp" in ""|/tmp/*|/var/tmp/*|/dev/shm/*) echo "WSL custom_binary_path resolves to a disallowed path" >&2; exit 14 ;; esac; mode="$(stat -c '%a' "$p" 2>/dev/null || true)"; case "$mode" in ""|*[2367]) echo "WSL custom_binary_path must not be world-writable" >&2; exit 15 ;; esac; dmode="$(stat -c '%a' "$(dirname "$p")" 2>/dev/null || true)"; case "$dmode" in ""|*[2367]) echo "WSL custom_binary_path parent directory must not be world-writable" >&2; exit 16 ;; esac; magic="$(head -c 4 "$p" 2>/dev/null | od -An -tx1 | tr -d ' \n')"; test "$magic" = "7f454c46" || {{ echo "WSL custom_binary_path must be a valid ELF binary" >&2; exit 17; }}"#
        )
    }

    #[cfg(target_os = "windows")]
    fn verify_wsl_custom_binary_in_wsl(
        cfg: &DaemonSupervisorConfig,
        bin: &str,
    ) -> Result<(), String> {
        validate_wsl_custom_binary_path(bin)?;
        let script = build_wsl_binary_verify_script(bin);
        let mut cmd = Command::new(system32_exe("wsl.exe"));
        if let Some(distro) = validated_wsl_distro_from_cfg(cfg) {
            cmd.args(["-d", &distro]);
        }
        cmd.args(["--", "bash", "-lc", &script]);
        apply_no_window(&mut cmd);
        let out = cmd
            .output()
            .map_err(|e| format!("Failed to verify WSL2 custom binary: {e}"))?;
        if !out.status.success() {
            let reason = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if reason.is_empty() {
                format!("WSL2 custom binary verification failed for '{bin}'")
            } else {
                reason
            });
        }
        Ok(())
    }

    /// Shell snippet executed inside WSL2 to spawn `metrodeck-daemon` detached from the
    /// transient `wsl.exe` session with explicit data/credentials/workspaces/log paths so
    /// WSL2 never SIGHUP-kills it on exit and it never writes relative `data/` into `/mnt/c`.
    pub fn build_wsl_spawn_script(bind: &str, bin: &str, db_path: Option<&str>) -> String {
        let db_arg = match db_path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => format!("--db {}", shell_single_quote(p)),
            None => r#"--db "$HOME/.local/share/metrodeck/metrodeck.db""#.to_string(),
        };
        format!(
            r#"BASE="$HOME/.local/share/metrodeck"; LOG="$BASE/logs/daemon.log"; mkdir -p "$BASE/logs" "$BASE/credentials" "$BASE/workspaces"; touch "$LOG"; cd "$BASE" && if command -v setsid >/dev/null 2>&1; then nohup setsid {} --bind {} {} --credentials-dir "$BASE/credentials" --workspaces-dir "$BASE/workspaces" >>"$LOG" 2>&1 </dev/null & else nohup {} --bind {} {} --credentials-dir "$BASE/credentials" --workspaces-dir "$BASE/workspaces" >>"$LOG" 2>&1 </dev/null & fi; PID=$!; disown "$PID" 2>/dev/null || true; sleep 0.3"#,
            shell_single_quote(bin),
            shell_single_quote(bind),
            db_arg,
            shell_single_quote(bin),
            shell_single_quote(bind),
            db_arg,
        )
    }

    /// Read the last `max_lines` non-empty lines from a daemon log file for crash diagnostics.
    pub fn read_recent_log_tail(path: &std::path::Path, max_lines: usize) -> Option<String> {
        let raw = fs::read_to_string(path).ok()?;
        let lines: Vec<&str> = raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            return None;
        }
        let start = lines.len().saturating_sub(max_lines);
        Some(lines[start..].join(" | "))
    }

    #[cfg(target_os = "windows")]
    fn read_wsl_log_tail(cfg: &DaemonSupervisorConfig, max_lines: usize) -> Option<String> {
        let mut cmd = Command::new(system32_exe("wsl.exe"));
        if let Some(distro) = validated_wsl_distro_from_cfg(cfg) {
            cmd.args(["-d", &distro]);
        }
        let script = format!(
            r#"tail -n {max_lines} "$HOME/.local/share/metrodeck/logs/daemon.log" 2>/dev/null || true"#
        );
        cmd.args(["--", "bash", "-lc", &script]);
        apply_no_window(&mut cmd);
        let out = cmd.output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            None
        } else {
            Some(lines.join(" | "))
        }
    }

    fn detect_wsl_binary(cfg: &DaemonSupervisorConfig) -> Option<String> {
        #[cfg(target_os = "windows")]
        {
            if let Some(custom) = cfg.custom_binary_path.as_deref() {
                let trimmed = custom.trim();
                if !trimmed.is_empty() {
                    if let Ok(validated) = validate_wsl_custom_binary_path(trimmed) {
                        if verify_wsl_custom_binary_in_wsl(cfg, &validated).is_ok() {
                            return Some(validated);
                        }
                    }
                    return None;
                }
            }
            let script = wsl_binary_discovery_script();
            let mut cmd = Command::new(system32_exe("wsl.exe"));
            if let Some(distro) = validated_wsl_distro_from_cfg(cfg) {
                cmd.args(["-d", &distro]);
            }
            cmd.args(["--", "bash", "-lc", script]);
            apply_no_window(&mut cmd);
            if let Ok(out) = cmd.output() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path.is_empty() {
                    return Some(path);
                }
            }
            None
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = cfg;
            None
        }
    }

    fn detect_binary(cfg: &DaemonSupervisorConfig) -> Option<String> {
        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            detect_wsl_binary(cfg).or_else(|| detect_native_binary(cfg))
        } else if cfg!(target_os = "windows") {
            detect_native_binary(cfg).or_else(|| detect_wsl_binary(cfg))
        } else {
            detect_native_binary(cfg)
        }
    }

    fn read_binary_version(cfg: &DaemonSupervisorConfig, bin_path: &str) -> Option<String> {
        let out = if cfg.backend == "wsl2" && cfg!(target_os = "windows") && !bin_path.contains('\\') {
            let mut cmd = Command::new(system32_exe("wsl.exe"));
            if let Some(distro) = validated_wsl_distro_from_cfg(cfg) {
                cmd.args(["-d", &distro]);
            }
            let script = format!("{} --version 2>/dev/null || true", shell_single_quote(bin_path));
            cmd.args(["--", "bash", "-lc", &script]);
            apply_no_window(&mut cmd);
            cmd.output().ok()?
        } else {
            let mut cmd = Command::new(bin_path);
            cmd.arg("--version");
            apply_no_window(&mut cmd);
            cmd.output().ok()?
        };
        // Parse "metrodeck-daemon 0.2.2 (sha branch profile target built …)" -> "0.2.2"
        parse_version_output(&String::from_utf8_lossy(&out.stdout))
    }

    pub enum SpawnedDaemon {
        Native {
            child: std::process::Child,
            action: String,
            log_file: Option<PathBuf>,
        },
        Wsl {
            action: String,
        },
    }

    impl SpawnedDaemon {
        pub fn action(&self) -> &str {
            match self {
                SpawnedDaemon::Native { action, .. } | SpawnedDaemon::Wsl { action } => action,
            }
        }
    }

    fn spawn_wsl_daemon(
        cfg: &DaemonSupervisorConfig,
        bind: &str,
        bin: &str,
    ) -> Result<SpawnedDaemon, String> {
        let bin_name = bin.rsplit('/').next().unwrap_or("");
        if !is_allowed_daemon_filename(bin_name, false) {
            return Err(format!(
                "Refusing to spawn non-daemon binary in WSL2 as metrodeck-daemon: {bin}"
            ));
        }
        if cfg
            .custom_binary_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
        {
            validate_wsl_custom_binary_path(bin)?;
            #[cfg(target_os = "windows")]
            verify_wsl_custom_binary_in_wsl(cfg, bin)?;
        }
        let script = build_wsl_spawn_script(bind, bin, cfg.db_path.as_deref());
        let mut cmd = Command::new(system32_exe("wsl.exe"));
        if let Some(distro) = validated_wsl_distro_from_cfg(cfg) {
            cmd.args(["-d", &distro]);
        }
        cmd.args(["--", "bash", "-lc", &script]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn WSL2 metrodeck-daemon: {e}"))?;
        // Reap the short-lived `wsl.exe` launcher process in the background.
        thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(SpawnedDaemon::Wsl {
            action: format!("Spawned WSL2 daemon ({bin}) on {bind}"),
        })
    }

    fn spawn_native_daemon(
        cfg: &DaemonSupervisorConfig,
        bind: &str,
        bin: &str,
    ) -> Result<SpawnedDaemon, String> {
        if !path_has_allowed_daemon_filename(bin) {
            return Err(format!("Refusing to spawn non-daemon binary as metrodeck-daemon: {bin}"));
        }
        if cfg
            .custom_binary_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
        {
            validate_custom_binary_path(bin)?;
        }
        let mut cmd = Command::new(bin);
        cmd.args(daemon_args(cfg, bind));
        if let Some(dir) = data_dir() {
            if fs::create_dir_all(&dir).is_ok() {
                cmd.current_dir(&dir);
            }
        }
        let log_file_path = log_path();
        let log_file = log_file_path.as_ref().and_then(|p| {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            rotate_daemon_log_if_oversized(p, DAEMON_LOG_MAX_BYTES);
            fs::OpenOptions::new().create(true).append(true).open(p).ok()
        });
        match log_file.as_ref().and_then(|f| Some((f.try_clone().ok()?, f.try_clone().ok()?))) {
            Some((out, err)) => {
                cmd.stdout(Stdio::from(out)).stderr(Stdio::from(err));
            }
            None => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        apply_no_window(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn native metrodeck-daemon ({bin}): {e}"))?;
        *owned_pid().lock().unwrap_or_else(|e| e.into_inner()) = Some(child.id());
        Ok(SpawnedDaemon::Native {
            child,
            action: format!("Spawned native daemon ({bin}) on {bind}"),
            log_file: log_file_path,
        })
    }

    fn spawn_daemon(cfg: &DaemonSupervisorConfig) -> Result<SpawnedDaemon, String> {
        let bind = if cfg.bind_addr.trim().is_empty() {
            "127.0.0.1:8420"
        } else {
            cfg.bind_addr.trim()
        };

        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            if let Some(bin) = detect_wsl_binary(cfg) {
                return spawn_wsl_daemon(cfg, bind, &bin);
            }
            // First-install fallback: Windows installers bundle `metrodeck-daemon.exe` next to
            // `MetroDeck.exe`. If WSL2 is enabled on the PC but no Linux daemon is installed inside
            // WSL2 yet, seamlessly install/launch the bundled native daemon instead of failing!
            let _ = install_or_upgrade(cfg);
            if let Some(native_bin) = detect_native_binary(cfg) {
                return spawn_native_daemon(cfg, bind, &native_bin);
            }
            Err(
                "Could not find metrodeck-daemon binary in WSL2 (~/.local/bin/metrodeck-daemon) or alongside MetroDeck.exe."
                    .to_string(),
            )
        } else {
            if let Err(e) = install_or_upgrade(cfg) {
                // Fall through to any existing binary, but surface the install failure if none.
                if detect_native_binary(cfg).is_none() {
                    return Err(format!("Could not install MetroDeck Core: {e}"));
                }
            }
            if let Some(native_bin) = detect_native_binary(cfg) {
                return spawn_native_daemon(cfg, bind, &native_bin);
            }
            if cfg!(target_os = "windows") {
                if let Some(wsl_bin) = detect_wsl_binary(cfg) {
                    return spawn_wsl_daemon(cfg, bind, &wsl_bin);
                }
            }
            Err(if cfg!(target_os = "windows") {
                "Could not find native metrodeck-daemon binary. Set custom binary path or switch to WSL2 backend."
                    .to_string()
            } else {
                "MetroDeck Core isn't installed: this build has no bundled daemon and none was found in ~/.local/share/metrodeck/bin, ~/.local/bin, /usr/local/bin or /opt/homebrew/bin."
                    .to_string()
            })
        }
    }

    fn stop_daemon(cfg: &DaemonSupervisorConfig) {
        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            let mut cmd = Command::new(system32_exe("wsl.exe"));
            if let Some(distro) = validated_wsl_distro_from_cfg(cfg) {
                cmd.args(["-d", &distro]);
            }
            cmd.args(["--", "bash", "-lc", "pkill -f '[m]etrodeck-daemon' 2>/dev/null || true"]);
            apply_no_window(&mut cmd);
            let _ = cmd.output();
        }
        #[cfg(target_os = "windows")]
        {
            let mut cmd = Command::new(system32_exe("taskkill.exe"));
            cmd.args(["/IM", "metrodeck-daemon.exe", "/F"]);
            apply_no_window(&mut cmd);
            let _ = cmd.output();
        }
        #[cfg(not(target_os = "windows"))]
        {
            // Prefer stopping only the app-managed daemon; fall back to the old broad
            // match if something is still answering on the bind address (explicit restart).
            stop_app_managed(cfg);
            thread::sleep(Duration::from_millis(300));
            if probe_health(&cfg.bind_addr).0 {
                let pkill_bin = resolve_unix_bin(&["/usr/bin/pkill", "/bin/pkill"], "pkill");
                let _ = Command::new(pkill_bin)
                    .args(["-f", "[m]etrodeck-daemon"])
                    .output();
            }
        }
    }

    pub fn is_daemon_update_available(
        running_version: Option<&str>,
        available_version: Option<&str>,
    ) -> bool {
        match (running_version, available_version) {
            (Some(rv), Some(av)) => version_newer(av, rv),
            _ => false,
        }
    }

    pub fn build_status(
        cfg: DaemonSupervisorConfig,
        last_action: Option<String>,
        check_version: bool,
        pre_probed_health: Option<HealthProbeResult>,
    ) -> DaemonSupervisorStatus {
        let (running, running_version, detail) =
            pre_probed_health.unwrap_or_else(|| probe_health(&cfg.bind_addr));
        // Never spawn `wsl.exe` when running on the native backend.
        let available_wsl_distros = if cfg.backend == "native" {
            Vec::new()
        } else {
            list_wsl_distros()
        };
        let detected_binary_path = detect_binary(&cfg);
        let available_version = if check_version {
            detected_binary_path
                .as_deref()
                .and_then(|p| read_binary_version(&cfg, p))
        } else {
            None
        };
        let update_available =
            is_daemon_update_available(running_version.as_deref(), available_version.as_deref());

        DaemonSupervisorStatus {
            supported: true,
            os: std::env::consts::OS.to_string(),
            config: cfg,
            running,
            running_version,
            available_wsl_distros,
            detected_binary_path,
            update_available,
            available_version,
            last_action,
            detail,
            host_mode_supported: HOST_MODE_SUPPORTED,
            installed_binary_path: installed_binary_path()
                .filter(|p| p.exists())
                .map(|p| p.to_string_lossy().into()),
            bundled_binary_path: bundled_binary_path().map(|p| p.to_string_lossy().into()),
            log_path: log_path().map(|p| p.to_string_lossy().into()),
        }
    }

    pub fn get_status() -> DaemonSupervisorStatus {
        let cfg = load_config();
        build_status(cfg, None, false, None)
    }

    fn validate_supervisor_bind_addr(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        let (host, port_str) = if let Some(rest) = trimmed.strip_prefix('[') {
            let (h, after) = rest
                .split_once("]:")
                .ok_or_else(|| format!("Invalid IPv6 bind_addr '{trimmed}' (expected [::1]:port)"))?;
            (h.to_ascii_lowercase(), after)
        } else {
            let (h, p) = trimmed
                .rsplit_once(':')
                .ok_or_else(|| format!("Invalid bind_addr '{trimmed}' (expected host:port)"))?;
            (h.to_ascii_lowercase(), p)
        };
        let port: u16 = port_str
            .parse()
            .map_err(|_| format!("Invalid port in bind_addr '{trimmed}'"))?;
        if port == 0 {
            return Err("bind_addr port must be non-zero".to_string());
        }
        let allow_non_loopback = allow_nonloopback_bind();
        let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");
        if !is_loopback && !allow_non_loopback {
            return Err(format!(
                "Refusing to bind local unauthenticated daemon to non-loopback address '{trimmed}' (use 127.0.0.1:<port> or localhost:<port>)"
            ));
        }
        Ok(trimmed.to_string())
    }

    pub fn validate_wsl_distro(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err("wsl_distro must be between 1 and 64 characters".to_string());
        }
        let mut chars = trimmed.chars();
        let first = chars.next().unwrap();
        if !first.is_ascii_alphanumeric()
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(format!(
                "Invalid wsl_distro '{trimmed}' (only A-Z, a-z, 0-9, '.', '_', '-' allowed, must start with alphanumeric)"
            ));
        }
        #[cfg(target_os = "windows")]
        {
            let installed = list_wsl_distros();
            if !installed.is_empty()
                && !installed
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(trimmed))
            {
                return Err(format!(
                    "Unknown WSL distro '{trimmed}' (not in installed WSL distributions)"
                ));
            }
        }
        Ok(trimmed.to_string())
    }

    fn validated_wsl_distro_from_cfg(cfg: &DaemonSupervisorConfig) -> Option<String> {
        cfg.wsl_distro
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|d| validate_wsl_distro(d).ok())
    }

    fn is_untrusted_binary_dir(canonical: &std::path::Path) -> bool {
        let norm = canonical.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let norm_stripped = norm.strip_prefix("//?/").unwrap_or(&norm);
        for prefix in [
            "/tmp/",
            "/var/tmp/",
            "/dev/shm/",
            "/private/tmp/",
            "/private/var/tmp/",
        ] {
            if norm_stripped.starts_with(prefix) || norm_stripped == prefix.trim_end_matches('/') {
                return true;
            }
        }
        if let Ok(temp_canon) = fs::canonicalize(std::env::temp_dir()) {
            if canonical.starts_with(&temp_canon) {
                return true;
            }
        }
        for comp in canonical.components() {
            if let std::path::Component::Normal(os) = comp {
                let seg = os.to_string_lossy().to_ascii_lowercase();
                if matches!(seg.as_str(), "downloads" | "temp" | "tmp") {
                    return true;
                }
            }
        }
        false
    }

    pub fn validate_custom_binary_path(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("custom_binary_path must not be empty".to_string());
        }
        if trimmed.chars().any(|c| c.is_control() || c == '\0') {
            return Err("custom_binary_path contains invalid control characters".to_string());
        }
        let path = std::path::Path::new(trimmed);
        let meta = fs::symlink_metadata(path)
            .map_err(|e| format!("custom_binary_path is not accessible: {e}"))?;
        if is_reparse_or_symlink(path) {
            return Err("custom_binary_path must not be a symbolic link or reparse point".to_string());
        }
        if !meta.file_type().is_file() {
            return Err("custom_binary_path must point to a regular file".to_string());
        }
        let canonical = fs::canonicalize(path)
            .map_err(|e| format!("Failed to canonicalize custom_binary_path: {e}"))?;
        if is_reparse_or_symlink(&canonical) {
            return Err("custom_binary_path resolved to a symbolic link or reparse point".to_string());
        }
        if is_untrusted_binary_dir(&canonical) {
            return Err(
                "custom_binary_path cannot reside in temporary or Downloads directories".to_string(),
            );
        }
        if is_world_writable(&canonical) {
            return Err("custom_binary_path must not be world-writable".to_string());
        }
        if let Some(parent) = canonical.parent() {
            if is_reparse_or_symlink(parent) {
                return Err(
                    "custom_binary_path parent directory must not be a symlink or reparse point"
                        .to_string(),
                );
            }
            if is_world_writable(parent) {
                return Err(
                    "custom_binary_path cannot reside in a world-writable directory".to_string(),
                );
            }
        }
        let file_name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if !is_allowed_daemon_filename(file_name, cfg!(target_os = "windows")) {
            return Err(format!(
                "custom_binary_path must point to an allowlisted metrodeck-daemon or ae-daemon executable (got '{file_name}')"
            ));
        }
        has_executable_magic_bytes(&canonical, cfg!(target_os = "windows"))?;
        Ok(canonical.to_string_lossy().into_owned())
    }

    pub fn validate_wsl_custom_binary_path(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("custom_binary_path must not be empty".to_string());
        }
        if trimmed.chars().any(|c| c.is_control() || c == '\0') {
            return Err("custom_binary_path contains invalid control characters".to_string());
        }
        if !trimmed.starts_with('/') {
            return Err("WSL custom_binary_path must be an absolute Linux path".to_string());
        }
        let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() || segments.iter().any(|s| *s == "." || *s == "..") {
            return Err("WSL custom_binary_path must not contain traversal segments".to_string());
        }
        let lower = trimmed.to_ascii_lowercase();
        for prefix in ["/tmp/", "/var/tmp/", "/dev/shm/"] {
            if lower.starts_with(prefix) {
                return Err(
                    "WSL custom_binary_path cannot reside in temporary directories".to_string(),
                );
            }
        }
        if segments.iter().any(|s| {
            let l = s.to_ascii_lowercase();
            matches!(l.as_str(), "downloads" | "temp" | "tmp")
        }) {
            return Err(
                "WSL custom_binary_path cannot reside in temporary or Downloads directories"
                    .to_string(),
            );
        }
        let file_name = segments.last().copied().unwrap_or("");
        if !is_allowed_daemon_filename(file_name, false) {
            return Err(format!(
                "WSL custom_binary_path must point to an allowlisted metrodeck-daemon or ae-daemon executable (got '{file_name}')"
            ));
        }
        Ok(trimmed.to_string())
    }

    pub fn update_config(args: SetDaemonBackendArgs) -> Result<DaemonSupervisorStatus, String> {
        let mut cfg = load_config();
        if let Some(b) = args.backend {
            let norm = b.trim().to_lowercase();
            if norm == "wsl2" || norm == "native" {
                cfg.backend = norm;
            } else {
                return Err(format!("Unsupported backend '{b}' (expected 'wsl2' or 'native')"));
            }
        }
        if let Some(d) = args.wsl_distro {
            let trimmed = d.trim();
            cfg.wsl_distro = if trimmed.is_empty() {
                None
            } else {
                Some(validate_wsl_distro(trimmed)?)
            };
        }
        if let Some(addr) = args.bind_addr {
            let trimmed = addr.trim();
            if !trimmed.is_empty() {
                cfg.bind_addr = validate_supervisor_bind_addr(trimmed)?;
            }
        }
        if let Some(v) = args.auto_start {
            cfg.auto_start = v;
        }
        if let Some(v) = args.auto_update {
            cfg.auto_update = v;
        }
        if let Some(p) = args.custom_binary_path {
            let trimmed = p.trim();
            cfg.custom_binary_path = if trimmed.is_empty() {
                None
            } else if cfg.backend == "wsl2" && cfg!(target_os = "windows") && trimmed.starts_with('/') {
                Some(validate_wsl_custom_binary_path(trimmed)?)
            } else {
                Some(validate_custom_binary_path(trimmed)?)
            };
        }
        if let Some(db) = args.db_path {
            let trimmed = db.trim().to_string();
            if !trimmed.is_empty() {
                reject_control_chars("db_path", &trimmed)?;
            }
            cfg.db_path = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(remote) = args.remote_server_url {
            let trimmed = remote.trim();
            cfg.remote_server_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        save_config(&cfg)?;
        Ok(build_status(cfg, Some("Saved supervisor configuration".to_string()), false, None))
    }

    /// Polls `/health` until it reports healthy or the wall-clock deadline (`max_wait`) expires.
    pub fn wait_for_health_with_probe<F>(
        max_wait: Duration,
        mut probe: F,
    ) -> Option<HealthProbeResult>
    where
        F: FnMut() -> HealthProbeResult,
    {
        let deadline = Instant::now() + max_wait;
        let initial_delay = HEALTH_POLL_INTERVAL.min(max_wait / 2);
        if !initial_delay.is_zero() {
            thread::sleep(initial_delay);
        }
        loop {
            let res = probe();
            if res.0 {
                return Some(res);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            thread::sleep(remaining.min(HEALTH_POLL_INTERVAL));
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    fn wait_for_health(bind_addr: &str, max_wait: Duration) -> Option<HealthProbeResult> {
        wait_for_health_with_probe(max_wait, || probe_health(bind_addr))
    }

    /// Wait for a newly spawned daemon to answer `/health` within `max_wait` (wall-clock),
    /// failing fast (<150ms) if a native child process exits early and surfacing the exit code
    /// + daemon log tail.
    pub fn wait_for_health_or_exit(
        cfg: &DaemonSupervisorConfig,
        spawned: SpawnedDaemon,
        max_wait: Duration,
    ) -> Result<(String, HealthProbeResult), String> {
        let bind_addr = effective_bind(cfg);
        wait_for_health_or_exit_with_probe(cfg, spawned, max_wait, move || probe_health(&bind_addr))
    }

    pub fn wait_for_health_or_exit_with_probe<F>(
        cfg: &DaemonSupervisorConfig,
        mut spawned: SpawnedDaemon,
        max_wait: Duration,
        mut probe: F,
    ) -> Result<(String, HealthProbeResult), String>
    where
        F: FnMut() -> HealthProbeResult,
    {
        let bind_addr = effective_bind(cfg);
        let deadline = Instant::now() + max_wait;
        let initial_delay = HEALTH_POLL_INTERVAL.min(max_wait / 2);
        if !initial_delay.is_zero() {
            thread::sleep(initial_delay);
        }
        loop {
            if let SpawnedDaemon::Native {
                ref mut child,
                ref log_file,
                ..
            } = spawned
            {
                if let Ok(Some(status)) = child.try_wait() {
                    let tail = log_file
                        .as_deref()
                        .and_then(|p| read_recent_log_tail(p, 6));
                    let code_str = match status.code() {
                        Some(code) => format!("exit code {code}"),
                        None => "terminated by signal".to_string(),
                    };
                    return Err(match tail {
                        Some(t) => format!(
                            "MetroDeck Core exited immediately ({code_str}). Recent log: {t}"
                        ),
                        None => format!("MetroDeck Core exited immediately ({code_str})."),
                    });
                }
            }
            let health = probe();
            if health.0 {
                let action = spawned.action().to_string();
                if let SpawnedDaemon::Native { mut child, .. } = spawned {
                    // Reap the child in the background if it later exits so it never becomes a zombie.
                    thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                return Ok((action, health));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(HEALTH_POLL_INTERVAL));
            if Instant::now() >= deadline {
                break;
            }
        }

        // Timed out without becoming healthy — capture recent log lines to explain why.
        let tail = match &spawned {
            SpawnedDaemon::Native { log_file, .. } => {
                log_file.as_deref().and_then(|p| read_recent_log_tail(p, 6))
            }
            SpawnedDaemon::Wsl { .. } => {
                #[cfg(target_os = "windows")]
                {
                    read_wsl_log_tail(cfg, 6)
                }
                #[cfg(not(target_os = "windows"))]
                {
                    None
                }
            }
        };
        if let SpawnedDaemon::Native { mut child, .. } = spawned {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(match tail {
            Some(t) => format!(
                "MetroDeck Core did not become healthy on {bind_addr}. Recent log: {t}"
            ),
            None => format!("MetroDeck Core did not become healthy on {bind_addr}."),
        })
    }

    /// Spawns the configured local daemon and waits for `/health`.
    /// On Windows, if the configured `wsl2` backend fails to become healthy (e.g., stale Linux
    /// binary, glibc mismatch, or transient `wsl.exe` exit), automatically falls back to the
    /// bundled native `metrodeck-daemon.exe` so local Core still comes online cleanly.
    fn spawn_and_wait_with_fallback(
        cfg: &DaemonSupervisorConfig,
        max_wait: Duration,
    ) -> Result<(String, HealthProbeResult), String> {
        let spawned = spawn_daemon(cfg)?;
        let was_wsl = matches!(spawned, SpawnedDaemon::Wsl { .. });
        match wait_for_health_or_exit(cfg, spawned, max_wait) {
            Ok(result) => Ok(result),
            Err(wsl_err) if was_wsl && cfg!(target_os = "windows") => {
                let mut native_cfg = cfg.clone();
                native_cfg.backend = "native".to_string();
                native_cfg.custom_binary_path = None;
                let _ = install_or_upgrade(&native_cfg);
                if let Some(native_bin) = detect_native_binary(&native_cfg) {
                    let bind = effective_bind(&native_cfg);
                    if let Ok(native_spawned) = spawn_native_daemon(&native_cfg, &bind, &native_bin)
                    {
                        if let Ok((native_action, health)) =
                            wait_for_health_or_exit(&native_cfg, native_spawned, max_wait)
                        {
                            return Ok((
                                format!(
                                    "{native_action} (auto-fallback from WSL2: {wsl_err})"
                                ),
                                health,
                            ));
                        }
                    }
                }
                Err(wsl_err)
            }
            Err(e) => Err(e),
        }
    }

    pub fn ensure_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        // Fast lock-free path: if attached to a remote daemon or local Core is already
        // healthy, return immediately without blocking on `spawn_lock()`.
        let cfg = load_config();
        if !supervises_own_daemon(cfg.remote_server_url.as_deref()) {
            let note = format!(
                "Attached to {} — not supervising a local daemon",
                cfg.remote_server_url.clone().unwrap_or_default()
            );
            return Ok(build_status(cfg, Some(note), false, None));
        }
        let initial_health = probe_health(&cfg.bind_addr);
        if initial_health.0 {
            return Ok(build_status(
                cfg,
                Some("Local daemon already running".to_string()),
                false,
                Some(initial_health),
            ));
        }

        // Slow path: serialize spawn so startup and UI callers never double-spawn.
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        if !supervises_own_daemon(cfg.remote_server_url.as_deref()) {
            let note = format!(
                "Attached to {} — not supervising a local daemon",
                cfg.remote_server_url.clone().unwrap_or_default()
            );
            return Ok(build_status(cfg, Some(note), false, None));
        }
        let health = probe_health(&cfg.bind_addr);
        if health.0 {
            return Ok(build_status(
                cfg,
                Some("Local daemon already running".to_string()),
                false,
                Some(health),
            ));
        }
        if cfg.host_mode && kick_host_service() {
            let health = wait_for_health(&cfg.bind_addr, DEFAULT_HEALTH_WAIT);
            return Ok(build_status(
                cfg,
                Some("Started Host mode service".into()),
                false,
                health,
            ));
        }
        // Poll up to 6 seconds (wall-clock) for /health to come online (failing fast on early
        // exit, and falling back from WSL2 to bundled native exe on Windows if needed).
        let (action, health) = spawn_and_wait_with_fallback(&cfg, DEFAULT_HEALTH_WAIT)?;
        Ok(build_status(cfg, Some(action), false, Some(health)))
    }

    pub fn ensure_local_daemon_on_startup() {
        // Fast lock-free path: if auto_start is off, attached to a remote, or Core is
        // already listening on bind_addr, exit immediately without taking `spawn_lock()`.
        let cfg = load_config();
        if !cfg.auto_start || !supervises_own_daemon(cfg.remote_server_url.as_deref()) {
            return;
        }
        if probe_health(&cfg.bind_addr).0 {
            return;
        }

        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        if !cfg.auto_start || !supervises_own_daemon(cfg.remote_server_url.as_deref()) {
            return;
        }
        if probe_health(&cfg.bind_addr).0 {
            return;
        }
        if cfg.host_mode && kick_host_service() {
            let _ = wait_for_health(&cfg.bind_addr, DEFAULT_HEALTH_WAIT);
            return;
        }
        // Hold the lock until the newly spawned daemon responds, exits early, or times out (up to 6s)
        // so concurrent frontend `ensure_local_daemon` calls simply observe it healthy!
        let _ = spawn_and_wait_with_fallback(&cfg, DEFAULT_HEALTH_WAIT);
    }

    pub fn restart_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        if cfg.host_mode && kick_host_service() {
            let health = wait_for_health(&cfg.bind_addr, DEFAULT_HEALTH_WAIT);
            return Ok(build_status(
                cfg,
                Some("Restarted Host mode service".into()),
                true,
                health,
            ));
        }
        stop_daemon(&cfg);
        thread::sleep(Duration::from_millis(450));
        let (action, health) = spawn_and_wait_with_fallback(&cfg, DEFAULT_HEALTH_WAIT)?;
        Ok(build_status(
            cfg,
            Some(format!("Restarted: {action}")),
            true,
            Some(health),
        ))
    }

    pub fn check_daemon_update(apply: bool) -> Result<DaemonSupervisorStatus, String> {
        let cfg = load_config();
        let status = build_status(cfg.clone(), Some("Checked daemon version".to_string()), true, None);
        if apply && status.update_available {
            return restart_local_daemon();
        }
        Ok(status)
    }
}

// ============================================================================
// Mobile stubs (Android / iOS) — zero desktop dependencies
// ============================================================================

#[cfg(mobile)]
mod mobile_stub {
    use super::*;

    fn unsupported_status(action: Option<String>) -> DaemonSupervisorStatus {
        DaemonSupervisorStatus {
            supported: false,
            os: std::env::consts::OS.to_string(),
            config: DaemonSupervisorConfig {
                backend: "remote".to_string(),
                auto_start: false,
                auto_update: false,
                ..DaemonSupervisorConfig::default()
            },
            running: false,
            running_version: None,
            available_wsl_distros: Vec::new(),
            detected_binary_path: None,
            update_available: false,
            available_version: None,
            last_action: action,
            host_mode_supported: false,
            installed_binary_path: None,
            bundled_binary_path: None,
            log_path: None,
            detail: "Local daemon supervision is desktop-only; mobile connects to a remote MetroDeck daemon or Hosted Machine.".to_string(),
        }
    }

    pub fn get_status() -> DaemonSupervisorStatus {
        unsupported_status(None)
    }

    pub fn update_config(_args: SetDaemonBackendArgs) -> Result<DaemonSupervisorStatus, String> {
        Ok(unsupported_status(Some("No-op on mobile".to_string())))
    }

    pub fn ensure_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        Ok(unsupported_status(Some("Remote-only on mobile".to_string())))
    }

    pub fn restart_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        Ok(unsupported_status(Some("Remote-only on mobile".to_string())))
    }

    pub fn check_daemon_update(_apply: bool) -> Result<DaemonSupervisorStatus, String> {
        Ok(unsupported_status(Some("Remote-only on mobile".to_string())))
    }
}

// ============================================================================
// Public Tauri IPC entrypoints
// ============================================================================

#[cfg(not(mobile))]
pub fn spawn_startup_auto_ensure() {
    std::thread::spawn(|| {
        desktop::ensure_local_daemon_on_startup();
    });
}

#[cfg(mobile)]
pub fn spawn_startup_auto_ensure() {}

static SKIP_DAEMON_SHUTDOWN_ON_EXIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Controls whether `shutdown_on_app_exit()` skips stopping the app-owned Core daemon.
/// Set before an in-place app relaunch or self-update handoff so the exiting old process
/// cannot race and terminate the incoming app's freshly started daemon.
pub fn set_skip_daemon_shutdown_on_exit(skip: bool) {
    SKIP_DAEMON_SHUTDOWN_ON_EXIT.store(skip, std::sync::atomic::Ordering::SeqCst);
}

/// Synchronously stops the app-owned daemon prior to spawning a relaunched/updated app
/// instance (no-op in Host mode or on mobile).
pub fn shutdown_owned_daemon_before_relaunch() {
    #[cfg(not(mobile))]
    desktop::shutdown_owned_daemon();
}

/// Stops the app-started daemon when the app quits (no-op in Host mode, during an
/// in-progress relaunch handoff, or on mobile).
pub fn shutdown_on_app_exit() {
    if SKIP_DAEMON_SHUTDOWN_ON_EXIT.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    #[cfg(not(mobile))]
    desktop::shutdown_owned_daemon();
}

/// Cheap state snapshot for the tray icon.
#[cfg(not(mobile))]
pub struct TraySnapshot {
    pub running: bool,
    pub version: Option<String>,
    pub host_mode: bool,
    pub host_mode_supported: bool,
    pub bind_addr: String,
    pub detail: String,
}

#[cfg(not(mobile))]
pub fn tray_snapshot() -> TraySnapshot {
    let cfg = desktop::load_config_fast();
    let (running, version, detail) = desktop::probe_health(&cfg.bind_addr);
    TraySnapshot {
        running,
        version,
        host_mode: cfg.host_mode,
        host_mode_supported: desktop::HOST_MODE_SUPPORTED,
        bind_addr: cfg.bind_addr,
        detail,
    }
}

#[cfg(not(mobile))]
pub fn tray_start() -> Result<DaemonSupervisorStatus, String> {
    desktop::ensure_local_daemon()
}

#[cfg(not(mobile))]
pub fn tray_restart() -> Result<DaemonSupervisorStatus, String> {
    desktop::restart_local_daemon()
}

#[cfg(not(mobile))]
pub fn tray_stop() -> Result<DaemonSupervisorStatus, String> {
    desktop::stop_local_daemon()
}

#[cfg(not(mobile))]
pub fn tray_set_host_mode(enabled: bool) -> Result<DaemonSupervisorStatus, String> {
    desktop::set_host_mode(enabled)
}

#[tauri::command]
pub async fn install_local_daemon() -> Result<DaemonInstallResult, String> {
    #[cfg(not(mobile))]
    {
        tauri::async_runtime::spawn_blocking(|| desktop::install_or_upgrade(&desktop::load_config()))
            .await
            .map_err(|e| format!("install task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        Err("Local daemon install is desktop-only".to_string())
    }
}

#[tauri::command]
pub async fn set_daemon_host_mode(enabled: bool) -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        tauri::async_runtime::spawn_blocking(move || desktop::set_host_mode(enabled))
            .await
            .map_err(|e| format!("host mode task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        let _ = enabled;
        Err("Host mode is desktop-only".to_string())
    }
}

#[tauri::command]
pub async fn stop_local_daemon() -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        tauri::async_runtime::spawn_blocking(desktop::stop_local_daemon)
            .await
            .map_err(|e| format!("stop task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        Err("Local daemon control is desktop-only".to_string())
    }
}

/// Opens the daemon log in the OS default viewer (Console on macOS).
#[tauri::command]
pub fn open_daemon_logs() -> Result<(), String> {
    #[cfg(not(mobile))]
    {
        let path = desktop::log_path().ok_or("Cannot resolve log path")?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if !path.exists() {
            let _ = std::fs::write(&path, "");
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("/usr/bin/open")
                .arg("--")
                .arg(&path)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("open logs failed: {e}"))
        }
        #[cfg(target_os = "windows")]
        {
            std::process::Command::new(desktop::windows_root_exe("explorer.exe"))
                .arg(&path)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("open logs failed: {e}"))
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let opener = desktop::resolve_unix_bin(&["/usr/bin/xdg-open", "/bin/xdg-open"], "xdg-open");
            std::process::Command::new(opener)
                .arg("--")
                .arg(&path)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("open logs failed: {e}"))
        }
    }
    #[cfg(mobile)]
    {
        Err("Logs are desktop-only".to_string())
    }
}

#[tauri::command]
pub async fn get_daemon_supervisor_status() -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        tauri::async_runtime::spawn_blocking(desktop::get_status)
            .await
            .map_err(|e| format!("status task failed: {e}"))
    }
    #[cfg(mobile)]
    {
        Ok(mobile_stub::get_status())
    }
}

#[tauri::command]
pub async fn set_daemon_backend(
    args: SetDaemonBackendArgs,
) -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        tauri::async_runtime::spawn_blocking(move || desktop::update_config(args))
            .await
            .map_err(|e| format!("backend config task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        mobile_stub::update_config(args)
    }
}

#[tauri::command]
pub async fn ensure_local_daemon() -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        // Blocking (spawn + health polling); keep it off the main thread so the UI stays live.
        tauri::async_runtime::spawn_blocking(desktop::ensure_local_daemon)
            .await
            .map_err(|e| format!("daemon task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        mobile_stub::ensure_local_daemon()
    }
}

#[tauri::command]
pub async fn restart_local_daemon() -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        // Blocking (spawn + health polling); keep it off the main thread so the UI stays live.
        tauri::async_runtime::spawn_blocking(desktop::restart_local_daemon)
            .await
            .map_err(|e| format!("daemon task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        mobile_stub::restart_local_daemon()
    }
}

#[tauri::command]
pub async fn check_daemon_update(apply: Option<bool>) -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        let apply = apply.unwrap_or(false);
        tauri::async_runtime::spawn_blocking(move || desktop::check_daemon_update(apply))
            .await
            .map_err(|e| format!("daemon task failed: {e}"))?
    }
    #[cfg(mobile)]
    {
        mobile_stub::check_daemon_update(apply.unwrap_or(false))
    }
}

/// Design invariants for the app-managed Core daemon. Each test pins a failure we shipped
/// once; change them only together with a deliberate design change.
#[cfg(all(test, not(mobile)))]
#[path = "daemon_supervisor_design_tests.rs"]
mod design_tests;

#[cfg(all(test, not(mobile)))]
mod tests {
    use super::desktop::probe_health;
    use super::DaemonSupervisorConfig;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn serve_once(response: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap().to_string();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        addr
    }

    #[test]
    fn probe_health_accepts_valid_metrodeck_json_200() {
        let addr = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true,\"service\":\"metrodeck\",\"version\":\"0.1.0\"}",
        );
        let (ok, ver, detail) = probe_health(&addr);
        assert!(ok, "expected healthy, got detail={detail}");
        assert_eq!(ver.as_deref(), Some("0.1.0"));
    }

    #[test]
    fn probe_health_rejects_non_200_and_non_metrodeck_servers() {
        let addr_500 = serve_once(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}",
        );
        assert!(!probe_health(&addr_500).0);

        let addr_html = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html>hello</html>",
        );
        assert!(!probe_health(&addr_html).0);

        let addr_not_ok = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":false}",
        );
        assert!(!probe_health(&addr_not_ok).0);
    }

    #[test]
    fn parses_daemon_version_output() {
        use super::desktop::parse_version_output;
        assert_eq!(
            parse_version_output("metrodeck-daemon 0.2.2 (a9abfc77 main release aarch64-apple-darwin built 2026-12-05T02:45:21Z)\n").as_deref(),
            Some("0.2.2")
        );
        assert_eq!(parse_version_output("metrodeck-daemon v1.4.0").as_deref(), Some("1.4.0"));
        assert_eq!(parse_version_output("garbage").as_deref(), None);
        assert_eq!(parse_version_output("").as_deref(), None);
    }

    #[test]
    fn compares_versions_numerically() {
        use super::desktop::{is_daemon_update_available, version_newer};
        assert!(version_newer("0.2.10", "0.2.9"));
        assert!(version_newer("1.0.0", "0.9.99"));
        assert!(!version_newer("0.2.2", "0.2.2"));
        assert!(!version_newer("0.2.1", "0.2.2"));
        assert!(!version_newer("0.2.2-beta.1", "0.2.2"));

        // P2-4: older or equal on-disk binary must never flag update_available=true
        assert!(is_daemon_update_available(Some("0.3.11"), Some("0.3.12")));
        assert!(!is_daemon_update_available(Some("0.3.12"), Some("0.3.12")));
        assert!(!is_daemon_update_available(Some("0.3.12"), Some("0.3.10")));
        assert!(!is_daemon_update_available(None, Some("0.3.12")));
        assert!(!is_daemon_update_available(Some("0.3.12"), None));
    }

    #[test]
    fn probe_health_falls_back_across_multiple_resolved_addrs() {
        use super::desktop::probe_health_addrs;
        use std::net::SocketAddr;

        // Bind a healthy IPv4 listener
        let healthy_addr_str = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true,\"service\":\"metrodeck\",\"version\":\"0.2.3\"}",
        );
        let healthy_sock: SocketAddr = healthy_addr_str.parse().unwrap();

        // Reserve a closed ephemeral port so the first address fails to connect
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let dead_sock: SocketAddr = format!("127.0.0.1:{dead_port}").parse().unwrap();

        let (ok, ver, detail) = probe_health_addrs(&[dead_sock, healthy_sock], "localhost:8420");
        assert!(ok, "expected fallback to second addr to succeed, got: {detail}");
        assert_eq!(ver.as_deref(), Some("0.2.3"));
    }

    #[test]
    fn probe_health_decodes_chunked_transfer_encoding() {
        let body = "{\"ok\":true,\"service\":\"metrodeck\",\"version\":\"0.2.9\"}";
        let chunked = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            body.len(),
            body
        );
        let leaked: &'static str = Box::leak(chunked.into_boxed_str());
        let addr = serve_once(leaked);
        let (ok, ver, detail) = probe_health(&addr);
        assert!(ok, "expected chunked health response to parse, got: {detail}");
        assert_eq!(ver.as_deref(), Some("0.2.9"));
    }

    #[test]
    fn read_recent_log_tail_extracts_last_nonempty_lines() {
        use super::desktop::read_recent_log_tail;
        let dir = std::env::temp_dir().join(format!(
            "mdt-sup-log-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let log_path = dir.join("daemon.log");
        std::fs::write(
            &log_path,
            "\nline 1\n\nline 2\n   \nline 3\nline 4: fatal bind error\n\n",
        )
        .unwrap();
        let tail = read_recent_log_tail(&log_path, 2).unwrap();
        assert_eq!(tail, "line 3 | line 4: fatal bind error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wsl_discovery_and_spawn_scripts_cover_standard_paths_and_detach() {
        use super::desktop::{build_wsl_spawn_script, wsl_binary_discovery_script};
        let disc = wsl_binary_discovery_script();
        assert!(disc.contains("$HOME/.local/bin/metrodeck-daemon"));
        assert!(disc.contains("$HOME/.local/share/metrodeck/bin/metrodeck-daemon"));
        assert!(disc.contains("$HOME/.cargo/bin/metrodeck-daemon"));
        assert!(disc.contains("/usr/local/bin/metrodeck-daemon"));

        let spawn = build_wsl_spawn_script(
            "127.0.0.1:8420",
            "/home/user/.local/bin/metrodeck-daemon",
            None,
        );
        assert!(spawn.contains("touch \"$LOG\""));
        assert!(spawn.contains("nohup setsid"));
        assert!(spawn.contains("--credentials-dir"));
        assert!(spawn.contains("--workspaces-dir"));
        assert!(spawn.contains("$BASE/logs/daemon.log"));
        assert!(spawn.contains("disown \"$PID\""));
        assert!(spawn.contains("sleep 0.3"));
    }

    #[test]
    fn windows_default_backend_prefers_bundled_native_over_wsl2() {
        use super::resolve_default_windows_backend;
        // Bundled/installed metrodeck-daemon.exe stays in lockstep with MetroDeck.exe updates,
        // so it must be preferred even when Ubuntu/WSL2 is installed.
        assert_eq!(resolve_default_windows_backend(true, true), "native");
        assert_eq!(resolve_default_windows_backend(true, false), "native");
        // Dev/unbundled Windows builds with WSL2 distros fall back to wsl2.
        assert_eq!(resolve_default_windows_backend(false, true), "wsl2");
        assert_eq!(resolve_default_windows_backend(false, false), "native");
    }

    #[test]
    fn install_or_upgrade_paths_installs_and_handles_same_path() {
        use super::desktop::install_or_upgrade_paths;
        let dir = std::env::temp_dir().join(format!(
            "mdt-sup-inst-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let bundled = dir.join("bundled-daemon.bin");
        let target = dir.join("bin").join("metrodeck-daemon.bin");
        std::fs::write(&bundled, b"fake-daemon-binary-v1").unwrap();

        let res = install_or_upgrade_paths(&bundled, &target).expect("install should succeed");
        assert_eq!(res.action, "installed");
        assert!(target.exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"fake-daemon-binary-v1");

        // Same canonical path must be a safe up_to_date no-op
        let same = install_or_upgrade_paths(&target, &target).expect("same path no-op");
        assert_eq!(same.action, "up_to_date");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_for_health_or_exit_fails_fast_with_exit_code_and_log_tail() {
        use super::desktop::{wait_for_health_or_exit, SpawnedDaemon};
        use std::process::{Command, Stdio};
        use std::time::Instant;

        let dir = std::env::temp_dir().join(format!(
            "mdt-sup-crash-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("daemon.log");
        let log_file = std::fs::File::create(&log_path).unwrap();
        let log_err = log_file.try_clone().unwrap();

        // Spawn a real child process that logs an error and exits immediately with code 42.
        let child = if cfg!(target_os = "windows") {
            Command::new("cmd.exe")
                .args(["/C", "echo Address already in use on 127.0.0.1:8420 & exit /B 42"])
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(log_err))
                .spawn()
                .expect("spawn failing cmd")
        } else {
            Command::new("sh")
                .args(["-c", "echo 'Address already in use on 127.0.0.1:8420' >&2; exit 42"])
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(log_err))
                .spawn()
                .expect("spawn failing sh")
        };

        // Pick a closed ephemeral port so probe_health won't accidentally match a live daemon.
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let cfg = DaemonSupervisorConfig {
            bind_addr: format!("127.0.0.1:{dead_port}"),
            ..DaemonSupervisorConfig::default()
        };
        let spawned = SpawnedDaemon::Native {
            child,
            action: "test".into(),
            log_file: Some(log_path.clone()),
        };

        let start = Instant::now();
        let err = wait_for_health_or_exit(&cfg, spawned, std::time::Duration::from_secs(6))
            .expect_err("expected immediate crash error");
        let elapsed = start.elapsed();

        assert!(
            elapsed.as_secs() < 3,
            "expected fail-fast crash detection (<3s), took {elapsed:?}"
        );
        assert!(err.contains("42"), "expected exit code 42 in error: {err}");
        assert!(
            err.contains("Address already in use"),
            "expected log tail in error: {err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_wsl_distro_rejects_flags_and_shell_metachars() {
        use super::desktop::validate_wsl_distro;
        assert_eq!(validate_wsl_distro("Ubuntu-24.04").unwrap(), "Ubuntu-24.04");
        assert_eq!(validate_wsl_distro("Debian_12").unwrap(), "Debian_12");
        assert!(validate_wsl_distro("").is_err());
        assert!(validate_wsl_distro("-e").is_err());
        assert!(validate_wsl_distro("--exec").is_err());
        assert!(validate_wsl_distro("Ubuntu; rm -rf /").is_err());
        assert!(validate_wsl_distro("Ubuntu\nEvil").is_err());
        assert!(validate_wsl_distro(&"a".repeat(65)).is_err());
    }

    #[test]
    fn validate_custom_binary_path_rejects_temp_downloads_and_symlinks() {
        use super::desktop::validate_custom_binary_path;
        let tmp_dir = std::env::temp_dir().join(format!("mdt-sec-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let tmp_bin = tmp_dir.join("metrodeck-daemon");
        std::fs::write(&tmp_bin, b"#!/bin/sh\n").unwrap();

        // Regular file in temp dir must be rejected
        assert!(validate_custom_binary_path(&tmp_bin.to_string_lossy()).is_err());

        // Directory (non-regular file) must be rejected
        assert!(validate_custom_binary_path(&tmp_dir.to_string_lossy()).is_err());

        // Symlink must be rejected
        #[cfg(unix)]
        {
            let link_path = tmp_dir.join("metrodeck-daemon-link");
            std::os::unix::fs::symlink(&tmp_bin, &link_path).unwrap();
            assert!(validate_custom_binary_path(&link_path.to_string_lossy()).is_err());
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn probe_health_rejects_crlf_and_caps_response_size() {
        use super::desktop::probe_health_addrs;
        use std::net::SocketAddr;

        let sock: SocketAddr = "127.0.0.1:8420".parse().unwrap();
        let (ok, _, detail) = probe_health_addrs(&[sock], "localhost:8420\r\nX-Injected: 1");
        assert!(!ok);
        assert!(detail.contains("control characters"), "got: {detail}");

        // Server sending > 64 KiB must be capped and not OOM or hang
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let header = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n";
                let _ = stream.write_all(header);
                let junk = vec![b' '; 128 * 1024];
                let _ = stream.write_all(&junk);
                let _ = stream.write_all(b"{\"ok\":true}");
                let _ = stream.flush();
            }
        });
        let (ok_big, _, _) = probe_health_addrs(&[addr], "127.0.0.1:8420");
        assert!(!ok_big, "oversized response past 64 KiB cap must not parse trailing JSON");
    }

    #[test]
    fn round2_rejects_script_extensions_control_chars_and_nonloopback_probes() {
        use super::desktop::{
            probe_health, try_systemd_unit, try_windows_task_xml, validate_wsl_custom_binary_path,
        };

        // WSL custom binary path rejects script extensions, traversal, and temp dirs
        assert_eq!(
            validate_wsl_custom_binary_path("/home/alice/.local/bin/metrodeck-daemon").unwrap(),
            "/home/alice/.local/bin/metrodeck-daemon"
        );
        for bad in [
            "/home/alice/.local/bin/metrodeck-daemon.sh",
            "/home/alice/.local/bin/metrodeck-daemon.py",
            "/home/alice/.local/bin/metrodeck-daemon.cmd",
            "/home/alice/.local/bin/metrodeck-daemon.bat",
            "/home/alice/.local/bin/metrodeck-daemon.ps1",
            "/home/alice/.local/bin/metrodeck-daemon.vbs",
            "/home/alice/.local/bin/metrodeck-daemon.js",
            "/tmp/metrodeck-daemon",
            "/home/alice/../bin/metrodeck-daemon",
            "relative/metrodeck-daemon",
            "/usr/bin/bash",
        ] {
            assert!(
                validate_wsl_custom_binary_path(bad).is_err(),
                "expected rejection for WSL binary path: {bad}"
            );
        }

        // systemd unit and Windows task XML reject CR/LF/NUL injection
        assert!(try_systemd_unit("/bin/metrodeck-daemon\nExecStart=/bin/sh", &[], "/w", "/l.log").is_err());
        assert!(try_systemd_unit("/bin/metrodeck-daemon", &["--db".into(), "/a\rb".into()], "/w", "/l.log").is_err());
        assert!(try_systemd_unit("/bin/metrodeck-daemon", &[], "/w\0x", "/l.log").is_err());
        assert!(try_windows_task_xml(r"C:\MetroDeck\metrodeck-daemon.exe", &["--db".into(), "a\nb".into()], r"C:\MetroDeck").is_err());

        // Windows task XML properly escapes embedded quotes in arguments
        let xml = try_windows_task_xml(
            r"C:\MetroDeck\metrodeck-daemon.exe",
            &["--db".into(), r#"C:\a"b\db"#.into()],
            r"C:\MetroDeck",
        )
        .unwrap();
        assert!(
            xml.contains(r"&quot;C:\a\&quot;b\db&quot;"),
            "expected escaped embedded quote in task XML, got: {xml}"
        );

        // Non-loopback health probe is refused unless METRODECK_ALLOW_NONLOOPBACK_BIND is set
        let (ok_remote, _, detail) = probe_health("192.0.2.1:8420");
        assert!(!ok_remote);
        assert!(
            detail.contains("non-loopback"),
            "expected non-loopback refusal detail, got: {detail}"
        );

        // Round-4 M-12: inside-WSL verification script rejects symlinks, non-ELF scripts,
        // and world-writable binaries while accepting a real 0755 ELF binary.
        use super::desktop::build_wsl_binary_verify_script;
        let verify_script = build_wsl_binary_verify_script("/home/alice/.local/bin/metrodeck-daemon");
        assert!(verify_script.contains("test ! -L"));
        assert!(verify_script.contains("test -f"));
        assert!(verify_script.contains("test -x"));
        assert!(verify_script.contains("7f454c46"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("mdt-wsl-verify-{}", std::process::id()));
            // Use a non-/tmp parent? Note verify script rejects /tmp/* via readlink -f,
            // so test both the ELF/symlink/world-writable checks and the /tmp rejection.
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("metrodeck-daemon");
            std::fs::write(&bin, b"\x7fELF\x02\x01\x01\x00").unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Running verify script against a path in /tmp must fail closed (exit 14)
            let out_tmp = std::process::Command::new("bash")
                .args(["-lc", &build_wsl_binary_verify_script(&bin.to_string_lossy())])
                .output()
                .unwrap();
            assert!(!out_tmp.status.success(), "verify script must reject /tmp paths");
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Round-3: strict allowlist rejects arbitrary extensions (.rb, .pl, .zsh, .php, etc.)
        use super::desktop::is_allowed_daemon_filename;
        assert!(is_allowed_daemon_filename("metrodeck-daemon", false));
        assert!(is_allowed_daemon_filename("ae-daemon", false));
        assert!(is_allowed_daemon_filename("metrodeck-daemon-x86_64-unknown-linux-gnu", false));
        assert!(is_allowed_daemon_filename("metrodeck-daemon.exe", true));
        assert!(is_allowed_daemon_filename("metrodeck-daemon-x86_64-pc-windows-msvc.exe", true));
        for bad_unix in [
            "metrodeck-daemon.rb",
            "metrodeck-daemon.pl",
            "metrodeck-daemon.zsh",
            "metrodeck-daemon.php",
            "metrodeck-daemon.awk",
            "metrodeck-daemon.mjs",
            "metrodeck-daemon.exe",
            "metrodeck-daemon-bad.sh",
            "metrodeck-daemon-",
            "bash",
        ] {
            assert!(
                !is_allowed_daemon_filename(bad_unix, false),
                "expected unix allowlist rejection for {bad_unix}"
            );
        }
        for bad_win in [
            "metrodeck-daemon",
            "metrodeck-daemon.ps1",
            "metrodeck-daemon.ps1.exe",
            "metrodeck-daemon.cmd",
            "evil.exe",
        ] {
            assert!(
                !is_allowed_daemon_filename(bad_win, true),
                "expected windows allowlist rejection for {bad_win}"
            );
        }

        // Round-3: try_systemd_unit escapes % -> %% and $ -> $$ and double-quotes paths
        let escaped_unit = try_systemd_unit(
            "/home/u%20/$USER/metrodeck-daemon",
            &["--db".into(), "/data/%h/$HOME/db".into()],
            "/work/%u/$DIR",
            "/logs/%t/$LOG.log",
        )
        .unwrap();
        assert!(escaped_unit.contains("ExecStart=\"/home/u%%20/$$USER/metrodeck-daemon\" \"--db\" \"/data/%%h/$$HOME/db\""));
        assert!(escaped_unit.contains("WorkingDirectory=\"/work/%%u/$$DIR\""));
        assert!(escaped_unit.contains("StandardOutput=append:\"/logs/%%t/$$LOG.log\""));
        assert!(escaped_unit.contains("StandardError=append:\"/logs/%%t/$$LOG.log\""));
    }

    #[test]
    fn wait_for_health_enforces_wall_clock_deadline_with_slow_probes() {
        use super::desktop::wait_for_health_with_probe;
        use std::time::{Duration, Instant};

        let mut calls = 0usize;
        let start = Instant::now();
        let res = wait_for_health_with_probe(Duration::from_millis(500), || {
            calls += 1;
            thread::sleep(Duration::from_millis(200));
            (false, None, "slow timeout".into())
        });
        let elapsed = start.elapsed();

        assert!(res.is_none(), "expected deadline timeout");
        assert!(
            elapsed < Duration::from_millis(1200),
            "expected wall-clock deadline enforcement (<1.2s), took {elapsed:?}"
        );
        assert!(
            (1..=3).contains(&calls),
            "expected bounded probe count (1..=3), got {calls}"
        );

        // Succeeds promptly when probe turns healthy on second attempt.
        let mut ok_calls = 0usize;
        let ok = wait_for_health_with_probe(Duration::from_secs(2), || {
            ok_calls += 1;
            if ok_calls >= 2 {
                (true, Some("0.9.0".into()), "Healthy".into())
            } else {
                (false, None, "starting".into())
            }
        });
        let (up, ver, _) = ok.expect("expected healthy probe result");
        assert!(up);
        assert_eq!(ver.as_deref(), Some("0.9.0"));
        assert_eq!(ok_calls, 2);
    }

    #[test]
    fn wait_for_health_or_exit_enforces_wall_clock_deadline_with_slow_probes() {
        use super::desktop::{wait_for_health_or_exit_with_probe, SpawnedDaemon};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let child = if cfg!(target_os = "windows") {
            Command::new("cmd.exe")
                .args(["/C", "ping -n 3 127.0.0.1 >NUL"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn short sleeper cmd")
        } else {
            Command::new("sh")
                .args(["-c", "sleep 2"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn short sleeper sh")
        };

        let cfg = DaemonSupervisorConfig {
            bind_addr: "127.0.0.1:8420".into(),
            ..DaemonSupervisorConfig::default()
        };
        let spawned = SpawnedDaemon::Native {
            child,
            action: "test-native".into(),
            log_file: None,
        };

        let mut calls = 0usize;
        let start = Instant::now();
        let err = wait_for_health_or_exit_with_probe(
            &cfg,
            spawned,
            Duration::from_millis(500),
            || {
                calls += 1;
                thread::sleep(Duration::from_millis(200));
                (false, None, "slow timeout".into())
            },
        )
        .expect_err("expected wall-clock deadline timeout error");
        let elapsed = start.elapsed();

        assert!(err.contains("did not become healthy"), "unexpected err: {err}");
        assert!(
            elapsed < Duration::from_millis(1200),
            "expected wall-clock deadline enforcement (<1.2s), took {elapsed:?}"
        );
        assert!(
            (1..=3).contains(&calls),
            "expected bounded probe count (1..=3), got {calls}"
        );
    }

    #[test]
    fn probe_health_orders_ipv4_ahead_of_ipv6() {
        use super::desktop::order_addrs_prefer_ipv4;
        use std::net::SocketAddr;

        let v6: SocketAddr = "[::1]:8420".parse().unwrap();
        let v4_a: SocketAddr = "127.0.0.1:8420".parse().unwrap();
        let v4_b: SocketAddr = "127.0.0.1:8421".parse().unwrap();
        let ordered = order_addrs_prefer_ipv4(&[v6, v4_a, v4_b]);
        assert_eq!(ordered, vec![v4_a, v4_b, v6]);
    }

    #[test]
    fn build_status_uses_pre_probed_health_without_reprobing() {
        use super::desktop::build_status;

        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let cfg = DaemonSupervisorConfig {
            backend: "native".into(),
            bind_addr: format!("127.0.0.1:{dead_port}"),
            ..DaemonSupervisorConfig::default()
        };
        let status = build_status(
            cfg,
            Some("Pre-probed".into()),
            false,
            Some((true, Some("9.9.9".into()), "Healthy (pre-probed)".into())),
        );
        assert!(status.running);
        assert_eq!(status.running_version.as_deref(), Some("9.9.9"));
        assert_eq!(status.detail, "Healthy (pre-probed)");
        assert!(status.available_wsl_distros.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn install_from_skips_version_spawn_when_binaries_unchanged() {
        use super::desktop::install_from;
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "mdt-sup-fast-skip-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let counter_file = dir.join("spawn-count.txt");
        let bundled = dir.join("App").join("metrodeck-daemon");
        let target = dir.join("bin").join("metrodeck-daemon");

        let write_counting_daemon = |path: &std::path::Path, version: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let tmp = path.with_file_name(format!(".tmp-{}", version));
            let script = format!(
                "#!/bin/sh\necho x >> \"{}\"\necho \"metrodeck-daemon {} (test)\"\n",
                counter_file.display(),
                version
            );
            std::fs::write(&tmp, script).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&tmp, path).unwrap();
        };
        let spawn_count = || -> usize {
            std::fs::read_to_string(&counter_file)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        };

        write_counting_daemon(&bundled, "0.5.0");

        // First call installs and runs bundled `--version` once.
        let r1 = install_from(&bundled, &target).unwrap();
        assert_eq!(r1.action, "installed");
        assert_eq!(r1.version.as_deref(), Some("0.5.0"));
        let count_after_install = spawn_count();
        assert_eq!(count_after_install, 1, "expected 1 --version spawn on fresh install");

        // Second call with unchanged binaries must hit the stamp and spawn ZERO processes.
        let r2 = install_from(&bundled, &target).unwrap();
        assert_eq!(r2.action, "up_to_date");
        assert_eq!(r2.version.as_deref(), Some("0.5.0"));
        assert_eq!(
            spawn_count(),
            count_after_install,
            "unchanged binaries must not spawn --version"
        );

        // Updating bundled invalidates the stamp and performs the upgrade.
        write_counting_daemon(&bundled, "0.6.0");
        let r3 = install_from(&bundled, &target).unwrap();
        assert_eq!(r3.action, "upgraded");
        assert_eq!(r3.version.as_deref(), Some("0.6.0"));
        let count_after_upgrade = spawn_count();
        assert!(
            count_after_upgrade > count_after_install,
            "changed bundled binary must run --version"
        );

        // Subsequent call after upgrade again skips --version spawns.
        let r4 = install_from(&bundled, &target).unwrap();
        assert_eq!(r4.action, "up_to_date");
        assert_eq!(r4.version.as_deref(), Some("0.6.0"));
        assert_eq!(
            spawn_count(),
            count_after_upgrade,
            "unchanged upgraded binaries must not spawn --version"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_stamp_roundtrip_and_fingerprint_change_detection() {
        use super::desktop::{file_fingerprint, read_install_stamp, write_install_stamp};

        let dir = std::env::temp_dir().join(format!(
            "mdt-sup-stamp-rt-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let bundled = dir.join("bundled.bin");
        let target = dir.join("target.bin");
        std::fs::write(&bundled, b"bin-v1").unwrap();
        std::fs::write(&target, b"bin-v1").unwrap();

        let bfp = file_fingerprint(&bundled).unwrap();
        let tfp = file_fingerprint(&target).unwrap();
        write_install_stamp(&target, bfp.clone(), tfp.clone(), Some("1.0.0".into()));

        let stamp = read_install_stamp(&target).expect("stamp should roundtrip");
        assert_eq!(stamp.installed_version.as_deref(), Some("1.0.0"));
        assert_eq!(stamp.bundled, bfp);
        assert_eq!(stamp.target, tfp);

        // Changing file size changes the fingerprint on every OS.
        std::fs::write(&bundled, b"bin-v2-longer").unwrap();
        let bfp2 = file_fingerprint(&bundled).unwrap();
        assert_ne!(bfp, bfp2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_daemon_log_if_oversized_rotates_to_prev_and_keeps_small_logs() {
        use super::desktop::rotate_daemon_log_if_oversized;

        let dir = std::env::temp_dir().join(format!(
            "mdt-sup-log-rot-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let log = dir.join("daemon.log");
        let prev = dir.join("daemon.log.prev");

        std::fs::write(&log, b"small").unwrap();
        rotate_daemon_log_if_oversized(&log, 1024);
        assert!(log.exists(), "small log must not be rotated");
        assert!(!prev.exists());

        std::fs::write(&log, vec![b'x'; 2048]).unwrap();
        rotate_daemon_log_if_oversized(&log, 1024);
        assert!(!log.exists(), "oversized log must be moved to .prev");
        assert_eq!(std::fs::metadata(&prev).unwrap().len(), 2048);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
