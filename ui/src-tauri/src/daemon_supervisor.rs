//! Desktop Core Daemon Supervisor (`metrodeck-daemon`) with WSL2 & Native OS backend support.
//!
//! All process-spawning and filesystem logic is gated with `#[cfg(not(mobile))]` so that
//! Tauri v2 Android/iOS builds compile cleanly with zero desktop dependencies.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonSupervisorConfig {
    /// `"wsl2"` (default on Windows when WSL2 is installed) or `"native"`.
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
}

fn default_backend() -> String {
    if cfg!(target_os = "windows") {
        "wsl2".to_string()
    } else {
        "native".to_string()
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
    use std::time::Duration;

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

    pub fn load_config() -> DaemonSupervisorConfig {
        let path = config_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<DaemonSupervisorConfig>(&raw) {
                return cfg;
            }
        }
        let mut cfg = DaemonSupervisorConfig::default();
        // On Windows, if WSL2 has no distros installed, gracefully default to native.
        #[cfg(target_os = "windows")]
        {
            if list_wsl_distros().is_empty() {
                cfg.backend = "native".to_string();
            }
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

    /// Minimal HTTP/1.1 GET `/health` probe using pure `std::net::TcpStream` (no extra crate deps).
    /// Requires an HTTP 200 response with valid MetroDeck JSON (`{"ok": true, ...}`) so unrelated
    /// local listeners or half-dead sockets never produce false-positive "running" states.
    pub fn probe_health(bind_addr: &str) -> (bool, Option<String>, String) {
        let addr_clean = bind_addr
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/');
        let resolved: Option<SocketAddr> = addr_clean
            .to_socket_addrs()
            .ok()
            .and_then(|mut iter| iter.next());
        let Some(sock) = resolved else {
            return (false, None, format!("Could not resolve {addr_clean}"));
        };

        let Ok(mut stream) = TcpStream::connect_timeout(&sock, Duration::from_millis(800)) else {
            return (false, None, format!("Daemon not listening on {addr_clean}"));
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));

        let req = format!(
            "GET /health HTTP/1.1\r\nHost: {addr_clean}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
        );
        if stream.write_all(req.as_bytes()).is_err() {
            return (
                false,
                None,
                format!("HTTP write failed while probing {addr_clean}"),
            );
        }

        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let Some((headers, body)) = text.split_once("\r\n\r\n") else {
            return (
                false,
                None,
                format!("Incomplete HTTP response from {addr_clean}"),
            );
        };
        let status_line = headers.lines().next().unwrap_or("");
        let is_http_200 = status_line.contains(" 200 ");
        if !is_http_200 {
            return (
                false,
                None,
                format!("Unexpected health status from {addr_clean}: {status_line}"),
            );
        }
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(body.trim()) {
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
                        "Healthy on {addr_clean}{}",
                        ver.as_deref()
                            .map(|v| format!(" (v{v})"))
                            .unwrap_or_default()
                    ),
                );
            }
            return (
                false,
                ver,
                format!("Health endpoint on {addr_clean} reported ok=false"),
            );
        }
        (
            false,
            None,
            format!("Non-MetroDeck service listening on {addr_clean}"),
        )
    }

    #[cfg(target_os = "windows")]
    fn is_wsl_enabled() -> bool {
        let mut cmd = Command::new("wsl.exe");
        cmd.arg("--status");
        apply_no_window(&mut cmd);
        cmd.output().map(|o| o.status.success()).unwrap_or(false)
    }

    pub fn list_wsl_distros() -> Vec<String> {
        #[cfg(target_os = "windows")]
        {
            if !is_wsl_enabled() {
                return Vec::new();
            }
            let mut cmd = Command::new("wsl.exe");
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

    fn detect_native_binary(cfg: &DaemonSupervisorConfig) -> Option<String> {
        if let Some(custom) = cfg.custom_binary_path.as_deref() {
            let trimmed = custom.trim();
            if !trimmed.is_empty() && PathBuf::from(trimmed).exists() {
                return Some(trimmed.to_string());
            }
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

    fn detect_wsl_binary(cfg: &DaemonSupervisorConfig) -> Option<String> {
        #[cfg(target_os = "windows")]
        {
            if let Some(custom) = cfg.custom_binary_path.as_deref() {
                if !custom.trim().is_empty() {
                    return Some(custom.trim().to_string());
                }
            }
            let script = r#"for p in "$HOME/.local/bin/metrodeck-daemon" "/usr/local/bin/metrodeck-daemon"; do if [ -x "$p" ]; then echo "$p"; exit 0; fi; done; command -v metrodeck-daemon 2>/dev/null || true"#;
            let mut cmd = Command::new("wsl.exe");
            if let Some(distro) = cfg.wsl_distro.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.args(["-d", distro]);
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
            let mut cmd = Command::new("wsl.exe");
            if let Some(distro) = cfg.wsl_distro.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.args(["-d", distro]);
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
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() {
            return None;
        }
        // Parse e.g. "metrodeck-daemon 0.1.0" -> "0.1.0"
        text.split_whitespace().last().map(|s| s.trim_start_matches('v').to_string())
    }

    fn spawn_wsl_daemon(cfg: &DaemonSupervisorConfig, bind: &str, bin: &str) -> Result<String, String> {
        let db_setup_and_arg = match cfg.db_path.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(p) => format!("--db {}", shell_single_quote(p)),
            None => r#"--db "$HOME/.local/share/metrodeck/metrodeck.db""#.to_string(),
        };
        let script = format!(
            r#"mkdir -p "$HOME/.local/share/metrodeck" && nohup {} --bind {} {} >>"$HOME/.local/share/metrodeck/daemon.log" 2>&1 </dev/null &"#,
            shell_single_quote(bin),
            shell_single_quote(bind),
            db_setup_and_arg
        );
        let mut cmd = Command::new("wsl.exe");
        if let Some(distro) = cfg.wsl_distro.as_deref().filter(|s| !s.trim().is_empty()) {
            cmd.args(["-d", distro]);
        }
        cmd.args(["--", "bash", "-lc", &script]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        cmd.spawn()
            .map_err(|e| format!("Failed to spawn WSL2 metrodeck-daemon: {e}"))?;
        Ok(format!("Spawned WSL2 daemon ({bin}) on {bind}"))
    }

    fn spawn_native_daemon(
        cfg: &DaemonSupervisorConfig,
        bind: &str,
        bin: &str,
    ) -> Result<String, String> {
        let mut cmd = Command::new(bin);
        cmd.args(["--bind", bind]);
        let db_path = cfg
            .db_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(default_native_db_path);
        if let Some(db) = db_path {
            if let Some(parent) = db.parent() {
                let _ = fs::create_dir_all(parent);
            }
            cmd.args(["--db", &db.to_string_lossy()]);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        cmd.spawn()
            .map_err(|e| format!("Failed to spawn native metrodeck-daemon ({bin}): {e}"))?;
        Ok(format!("Spawned native daemon ({bin}) on {bind}"))
    }

    fn spawn_daemon(cfg: &DaemonSupervisorConfig) -> Result<String, String> {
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
            // WSL2 yet, seamlessly launch the bundled native daemon instead of failing!
            if let Some(native_bin) = detect_native_binary(cfg) {
                return spawn_native_daemon(cfg, bind, &native_bin);
            }
            Err(
                "Could not find metrodeck-daemon binary in WSL2 (~/.local/bin/metrodeck-daemon) or alongside MetroDeck.exe."
                    .to_string(),
            )
        } else {
            if let Some(native_bin) = detect_native_binary(cfg) {
                return spawn_native_daemon(cfg, bind, &native_bin);
            }
            if cfg!(target_os = "windows") {
                if let Some(wsl_bin) = detect_wsl_binary(cfg) {
                    return spawn_wsl_daemon(cfg, bind, &wsl_bin);
                }
            }
            Err(
                "Could not find native metrodeck-daemon binary. Set custom binary path or switch to WSL2 backend."
                    .to_string(),
            )
        }
    }

    fn stop_daemon(cfg: &DaemonSupervisorConfig) {
        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            let mut cmd = Command::new("wsl.exe");
            if let Some(distro) = cfg.wsl_distro.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.args(["-d", distro]);
            }
            cmd.args(["--", "bash", "-lc", "pkill -f '[m]etrodeck-daemon' 2>/dev/null || true"]);
            apply_no_window(&mut cmd);
            let _ = cmd.output();
        }
        if cfg!(target_os = "windows") {
            let mut cmd = Command::new("taskkill");
            cmd.args(["/IM", "metrodeck-daemon.exe", "/F"]);
            apply_no_window(&mut cmd);
            let _ = cmd.output();
        } else {
            let _ = Command::new("pkill")
                .args(["-f", "[m]etrodeck-daemon"])
                .output();
        }
    }

    pub fn build_status(
        cfg: DaemonSupervisorConfig,
        last_action: Option<String>,
        check_version: bool,
    ) -> DaemonSupervisorStatus {
        let (running, running_version, detail) = probe_health(&cfg.bind_addr);
        let available_wsl_distros = list_wsl_distros();
        let detected_binary_path = detect_binary(&cfg);
        let available_version = if check_version {
            detected_binary_path
                .as_deref()
                .and_then(|p| read_binary_version(&cfg, p))
        } else {
            None
        };
        let update_available = match (&running_version, &available_version) {
            (Some(rv), Some(av)) => rv != av,
            _ => false,
        };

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
        }
    }

    pub fn get_status() -> DaemonSupervisorStatus {
        let cfg = load_config();
        build_status(cfg, None, false)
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
            let trimmed = d.trim().to_string();
            cfg.wsl_distro = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(addr) = args.bind_addr {
            let trimmed = addr.trim();
            if !trimmed.is_empty() {
                cfg.bind_addr = trimmed.to_string();
            }
        }
        if let Some(v) = args.auto_start {
            cfg.auto_start = v;
        }
        if let Some(v) = args.auto_update {
            cfg.auto_update = v;
        }
        if let Some(p) = args.custom_binary_path {
            let trimmed = p.trim().to_string();
            cfg.custom_binary_path = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(db) = args.db_path {
            let trimmed = db.trim().to_string();
            cfg.db_path = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        save_config(&cfg)?;
        Ok(build_status(cfg, Some("Saved supervisor configuration".to_string()), false))
    }

    fn wait_for_health(bind_addr: &str, max_attempts: usize) -> bool {
        for _ in 0..max_attempts {
            thread::sleep(Duration::from_millis(250));
            let (up, _, _) = probe_health(bind_addr);
            if up {
                return true;
            }
        }
        false
    }

    pub fn ensure_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        let (running, _, _) = probe_health(&cfg.bind_addr);
        if running {
            return Ok(build_status(
                cfg,
                Some("Local daemon already running".to_string()),
                false,
            ));
        }
        let action = spawn_daemon(&cfg)?;
        // Poll up to 8 seconds for /health to come online (handles cold WSL2 boots cleanly).
        let _ = wait_for_health(&cfg.bind_addr, 32);
        Ok(build_status(cfg, Some(action), false))
    }

    pub fn ensure_local_daemon_on_startup() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        if !cfg.auto_start {
            return;
        }
        // Fast path: if the daemon is already listening on bind_addr, do not spawn
        // any WSL / shell probe subprocesses on desktop app launch.
        let (running, _, _) = probe_health(&cfg.bind_addr);
        if running {
            return;
        }
        if spawn_daemon(&cfg).is_ok() {
            // Hold the lock until the newly spawned daemon responds or times out (up to 6s)
            // so concurrent frontend `ensure_local_daemon` calls simply observe it healthy!
            let _ = wait_for_health(&cfg.bind_addr, 24);
        }
    }

    pub fn restart_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let cfg = load_config();
        stop_daemon(&cfg);
        thread::sleep(Duration::from_millis(450));
        let action = spawn_daemon(&cfg)?;
        let _ = wait_for_health(&cfg.bind_addr, 32);
        Ok(build_status(
            cfg,
            Some(format!("Restarted: {action}")),
            true,
        ))
    }

    pub fn check_daemon_update(apply: bool) -> Result<DaemonSupervisorStatus, String> {
        let cfg = load_config();
        let status = build_status(cfg.clone(), Some("Checked daemon version".to_string()), true);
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

#[tauri::command]
pub fn get_daemon_supervisor_status() -> DaemonSupervisorStatus {
    #[cfg(not(mobile))]
    {
        desktop::get_status()
    }
    #[cfg(mobile)]
    {
        mobile_stub::get_status()
    }
}

#[tauri::command]
pub fn set_daemon_backend(args: SetDaemonBackendArgs) -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        desktop::update_config(args)
    }
    #[cfg(mobile)]
    {
        mobile_stub::update_config(args)
    }
}

#[tauri::command]
pub fn ensure_local_daemon() -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        desktop::ensure_local_daemon()
    }
    #[cfg(mobile)]
    {
        mobile_stub::ensure_local_daemon()
    }
}

#[tauri::command]
pub fn restart_local_daemon() -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        desktop::restart_local_daemon()
    }
    #[cfg(mobile)]
    {
        mobile_stub::restart_local_daemon()
    }
}

#[tauri::command]
pub fn check_daemon_update(apply: Option<bool>) -> Result<DaemonSupervisorStatus, String> {
    #[cfg(not(mobile))]
    {
        desktop::check_daemon_update(apply.unwrap_or(false))
    }
    #[cfg(mobile)]
    {
        mobile_stub::check_daemon_update(apply.unwrap_or(false))
    }
}

#[cfg(all(test, not(mobile)))]
mod tests {
    use super::desktop::probe_health;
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
}
