//! Desktop Core Daemon Supervisor (`ae-daemon`) with WSL2 & Native OS backend support.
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
    /// Automatically start the local `ae-daemon` when the desktop app launches.
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// Automatically check for and apply newer local `ae-daemon` binaries.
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
    use std::thread;
    use std::time::Duration;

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
                    .join("auto-entity")
                    .join("supervisor.json");
            }
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg)
                .join("auto-entity")
                .join("supervisor.json");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("auto-entity")
                .join("supervisor.json");
        }
        PathBuf::from("auto-entity-supervisor.json")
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
            return (true, None, format!("TCP open on {addr_clean} (HTTP write failed)"));
        }

        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        if let Some((_, body)) = text.split_once("\r\n\r\n") {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(body.trim()) {
                let ver = json
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let ok = json.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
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
            }
        }
        (true, None, format!("Daemon reachable on {addr_clean}"))
    }

    pub fn list_wsl_distros() -> Vec<String> {
        #[cfg(target_os = "windows")]
        {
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
                .filter(|l| !l.is_empty() && !l.starts_with("docker-desktop"))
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

    fn detect_native_binary(cfg: &DaemonSupervisorConfig) -> Option<String> {
        if let Some(custom) = cfg.custom_binary_path.as_deref() {
            let trimmed = custom.trim();
            if !trimmed.is_empty() && PathBuf::from(trimmed).exists() {
                return Some(trimmed.to_string());
            }
        }
        let exe_names: &[&str] = if cfg!(target_os = "windows") {
            &["metrodeck-daemon.exe", "ae-daemon.exe"]
        } else {
            &["metrodeck-daemon", "ae-daemon"]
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
                    candidates.push(PathBuf::from(&local).join("metrodeck").join(exe_name));
                    candidates.push(PathBuf::from(&local).join("auto-entity").join(exe_name));
                }
                candidates.push(
                    PathBuf::from(r"M:\Development\home\auto-entity\main\target\release")
                        .join(exe_name),
                );
                candidates.push(
                    PathBuf::from(r"M:\Development\home\auto-entity\main\target\debug")
                        .join(exe_name),
                );
            } else {
                if let Ok(home) = std::env::var("HOME") {
                    candidates.push(PathBuf::from(&home).join(".local/bin").join(exe_name));
                }
                candidates.push(PathBuf::from("/usr/local/bin").join(exe_name));
                candidates.push(
                    PathBuf::from("/mnt/m/Development/home/auto-entity/main/target/release")
                        .join(exe_name),
                );
                candidates.push(
                    PathBuf::from("/mnt/m/Development/home/auto-entity/main/target/debug")
                        .join(exe_name),
                );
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
            let script = r#"for p in "$HOME/.local/bin/metrodeck-daemon" "/usr/local/bin/metrodeck-daemon" "/mnt/m/Development/home/auto-entity/main/target/release/metrodeck-daemon" "/mnt/m/Development/home/auto-entity/main/target/debug/metrodeck-daemon" "$HOME/.local/bin/ae-daemon" "/usr/local/bin/ae-daemon" "/mnt/m/Development/home/auto-entity/main/target/release/ae-daemon" "/mnt/m/Development/home/auto-entity/main/target/debug/ae-daemon"; do if [ -x "$p" ]; then echo "$p"; exit 0; fi; done; command -v metrodeck-daemon 2>/dev/null || command -v ae-daemon 2>/dev/null || true"#;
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
            detect_wsl_binary(cfg)
        } else {
            detect_native_binary(cfg)
        }
    }

    fn read_binary_version(cfg: &DaemonSupervisorConfig, bin_path: &str) -> Option<String> {
        let out = if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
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
        // Parse e.g. "ae-daemon 0.1.0" -> "0.1.0"
        text.split_whitespace().last().map(|s| s.trim_start_matches('v').to_string())
    }

    fn spawn_daemon(cfg: &DaemonSupervisorConfig) -> Result<String, String> {
        let bind = if cfg.bind_addr.trim().is_empty() {
            "127.0.0.1:8420"
        } else {
            cfg.bind_addr.trim()
        };

        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            let bin = detect_wsl_binary(cfg).ok_or_else(|| {
                "Could not find ae-daemon binary inside WSL2 (~/.local/bin/ae-daemon or workspace target).".to_string()
            })?;
            let db_arg = cfg
                .db_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|p| format!(" --db {}", shell_single_quote(p)))
                .unwrap_or_else(|| " --db /tmp/auto-entity-dev.db".to_string());
            let script = format!(
                "nohup {} --bind {}{} >/tmp/ae-daemon-supervised.log 2>&1 </dev/null &",
                shell_single_quote(&bin),
                shell_single_quote(bind),
                db_arg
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
                .map_err(|e| format!("Failed to spawn WSL2 ae-daemon: {e}"))?;
            Ok(format!("Spawned WSL2 daemon ({bin}) on {bind}"))
        } else {
            let bin = detect_native_binary(cfg).ok_or_else(|| {
                "Could not find native ae-daemon binary. Set custom binary path or switch to WSL2 backend.".to_string()
            })?;
            let mut cmd = Command::new(&bin);
            cmd.args(["--bind", bind]);
            if let Some(db) = cfg.db_path.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.args(["--db", db]);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply_no_window(&mut cmd);
            cmd.spawn()
                .map_err(|e| format!("Failed to spawn native ae-daemon ({bin}): {e}"))?;
            Ok(format!("Spawned native daemon ({bin}) on {bind}"))
        }
    }

    fn stop_daemon(cfg: &DaemonSupervisorConfig) {
        if cfg.backend == "wsl2" && cfg!(target_os = "windows") {
            let mut cmd = Command::new("wsl.exe");
            if let Some(distro) = cfg.wsl_distro.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.args(["-d", distro]);
            }
            cmd.args(["--", "bash", "-lc", "pkill -f '([m]etrodeck-daemon|[a]e-daemon)' 2>/dev/null || true"]);
            apply_no_window(&mut cmd);
            let _ = cmd.output();
        } else if cfg!(target_os = "windows") {
            for img in ["metrodeck-daemon.exe", "ae-daemon.exe"] {
                let mut cmd = Command::new("taskkill");
                cmd.args(["/IM", img, "/F"]);
                apply_no_window(&mut cmd);
                let _ = cmd.output();
            }
        } else {
            let _ = Command::new("pkill")
                .args(["-f", "([m]etrodeck-daemon|[a]e-daemon)"])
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

    pub fn ensure_local_daemon() -> Result<DaemonSupervisorStatus, String> {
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
        // Poll up to 4 seconds for /health to come online.
        for _ in 0..16 {
            thread::sleep(Duration::from_millis(250));
            let (up, _, _) = probe_health(&cfg.bind_addr);
            if up {
                break;
            }
        }
        Ok(build_status(cfg, Some(action), false))
    }

    pub fn ensure_local_daemon_on_startup() {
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
        let _ = spawn_daemon(&cfg);
    }

    pub fn restart_local_daemon() -> Result<DaemonSupervisorStatus, String> {
        let cfg = load_config();
        stop_daemon(&cfg);
        thread::sleep(Duration::from_millis(400));
        let action = spawn_daemon(&cfg)?;
        for _ in 0..16 {
            thread::sleep(Duration::from_millis(250));
            let (up, _, _) = probe_health(&cfg.bind_addr);
            if up {
                break;
            }
        }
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
            detail: "Local daemon supervision is desktop-only; mobile connects to a remote Auto-Entity daemon or Hosted PC Infra.".to_string(),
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
