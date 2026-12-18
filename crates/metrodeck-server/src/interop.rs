//! Bidirectional WSL ↔ Windows cross-boundary session & path interop engine.
//!
//! Enables two unique workflows seamlessly with strict MetroDeck credential isolation:
//! 1. **WSL daemon → Windows session** (`execution_target = "windows"`):
//!    - Translates workspace & isolated credential paths via `wslpath` / `/mnt/<drive>` mapping.
//!    - Forwards isolated config directories (`/p`) and API keys / MetroDeck metadata (`/w`)
//!      into native Windows `.exe` processes via `WSLENV`.
//!    - Auto-discovers installed Windows CLIs (`claude.exe`, `agy.exe`, `codex.exe`, `pwsh.exe`,
//!      `powershell.exe`) and bridges MetroDeck's MCP server back into WSL via `wsl.exe`.
//! 2. **Windows daemon → WSL session** (`execution_target = "wsl"`):
//!    - Discovers installed WSL distros (`wsl.exe -l -q`).
//!    - Translates Windows paths (`C:\...`, `\\wsl.localhost\...`) into WSL POSIX paths (`/mnt/c/...`).
//!    - Forwards isolated config dirs (`/p/u`) and tokens (`/u`) via `WSLENV` and executes
//!      sessions inside WSL (`wsl.exe -d <distro> -- ...`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use metrodeck_protocol::{AgentRuntime, HostEnvironmentCapabilities, SessionExecutionTarget};
use axum::Json;
use serde_json::{json, Value};

/// Environment variable names holding filesystem paths that WSL should translate across
/// the Linux ↔ Windows boundary via `WSLENV` `/p`.
const PATH_ENV_KEYS: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GEMINI_CLI_HOME",
    "AGY_HOME",
    "GH_CONFIG_DIR",
    "GLAB_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

/// Non-path environment variables forwarded **bidirectionally** across WSL ↔ Windows
/// (omitting `/w` and `/u` in `WSLENV`) so nested `WSL -> Windows -> wsl.exe` calls
/// (such as Windows `git.exe` calling `wsl.exe -- git-credential-ae`) receive them too!
const BIDIR_ENV_KEYS: &[&str] = &["AE_DAEMON_URL", "AE_GIT_BROKER_TOKEN", "AE_MCP_TOKEN"];

/// Non-path environment variables safe & useful to forward into Windows `.exe` processes
/// (never forwards Linux `PATH`, `HOME`, or Linux `#!/bin/sh` git credential helper paths!).
const VALUE_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITLAB_TOKEN",
    "GITLAB_ACCESS_TOKEN",
    "GITLAB_HOST",
    "GIT_AUTHOR_NAME",
    "GIT_COMMITTER_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_EMAIL",
    "GIT_TERMINAL_PROMPT",
    "AE_AGENT_ID",
    "AE_AGENT_NAME",
    "AE_AGENT_ROLE",
    "AE_PROJECT_ID",
    "AE_CONVERSATION_ID",
    "AE_GIT_PIPELINE_MODE",
    "TERM",
    "COLORTERM",
];

/// Identify the daemon's own host OS (`"wsl" | "windows" | "macos" | "linux"`).
pub fn detect_daemon_os() -> &'static str {
    if cfg!(target_os = "windows") {
        return "windows";
    }
    if cfg!(target_os = "macos") {
        return "macos";
    }
    if is_running_in_wsl() {
        return "wsl";
    }
    "linux"
}

pub fn is_running_in_wsl() -> bool {
    if cfg!(target_os = "windows") || cfg!(target_os = "macos") {
        return false;
    }
    if std::env::var("WSL_DISTRO_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some()
    {
        return true;
    }
    std::fs::read_to_string("/proc/version")
        .map(|v| {
            let l = v.to_ascii_lowercase();
            l.contains("microsoft") || l.contains("wsl")
        })
        .unwrap_or(false)
}

pub fn current_wsl_distro() -> Option<String> {
    std::env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolve the effective target (`Native`, `Windows`, or `Wsl`), collapsing same-OS requests
/// cleanly (e.g. `Wsl` on a WSL daemon runs natively in WSL; `Windows` on a Windows daemon runs natively).
pub fn is_cross_to_windows(target: SessionExecutionTarget) -> bool {
    target == SessionExecutionTarget::Windows && is_running_in_wsl()
}

pub fn is_cross_to_wsl(target: SessionExecutionTarget) -> bool {
    target == SessionExecutionTarget::Wsl && cfg!(target_os = "windows")
}

/// Convert a Linux/WSL path into a Windows path:
/// - `/mnt/m/Development/foo` -> `M:\Development\foo` (fast pure-Rust path)
/// - `/home/user/repo` -> `\\wsl.localhost\<distro>\home\user\repo` (via `wslpath -w` or deterministic fallback)
pub fn linux_to_windows_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Already looks like a Windows drive or UNC path
    if trimmed.starts_with(r"\\")
        || (trimmed.len() >= 2 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed.as_bytes()[1] == b':')
    {
        return trimmed.replace('/', "\\");
    }

    // Fast path for DrvFs mount points (`/mnt/c/...`, `/mnt/m/...`)
    if let Some(rest) = trimmed.strip_prefix("/mnt/") {
        let bytes = rest.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii_alphabetic() {
            return format!("{}:\\", (bytes[0] as char).to_ascii_uppercase());
        }
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b'/' {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            let tail = rest[2..].replace('/', "\\");
            return format!("{drive}:\\{tail}");
        }
    }

    // Try `wslpath -w` when running inside WSL
    if is_running_in_wsl() {
        if let Ok(out) = std::process::Command::new("wslpath")
            .args(["-w", trimmed])
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
        if let Some(distro) = current_wsl_distro() {
            let rel = trimmed.trim_start_matches('/').replace('/', "\\");
            return format!(r"\\wsl.localhost\{distro}\{rel}");
        }
    }

    trimmed.to_string()
}

/// Convert a Windows path (`M:\Dev\repo`, `M:/Dev/repo`, `\\wsl.localhost\Ubuntu\home\u`)
/// into a WSL POSIX path (`/mnt/m/Dev/repo`, `/home/u`).
pub fn windows_to_wsl_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('/') {
        return trimmed.to_string();
    }

    // Handle UNC WSL paths: `\\wsl.localhost\<distro>\...` or `\\wsl$\<distro>\...`
    let normalized = trimmed.replace('/', "\\");
    for prefix in [r"\\wsl.localhost\", r"\\wsl$\"] {
        if let Some(rest) = normalized
            .to_ascii_lowercase()
            .strip_prefix(prefix)
            .map(|_| &normalized[prefix.len()..])
        {
            if let Some((_, inner)) = rest.split_once('\\') {
                return format!("/{}", inner.replace('\\', "/").trim_start_matches('/'));
            }
            return "/".to_string();
        }
    }

    // Handle Windows drive paths: `C:\Users\...` or `M:\Development\...`
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = normalized[2..].trim_start_matches('\\').replace('\\', "/");
        if rest.is_empty() {
            return format!("/mnt/{drive}");
        }
        return format!("/mnt/{drive}/{rest}");
    }

    trimmed.replace('\\', "/")
}

/// Build the `WSLENV` string to forward isolated MetroDeck env vars from **WSL → Windows**.
///
/// - Path vars (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_CLI_HOME`, etc.) use `/p` so WSL
///   automatically translates POSIX paths into Windows `M:\...` or `\\wsl.localhost\...` paths.
/// - Non-path vars (API keys, `GH_TOKEN`, `AE_DAEMON_URL`, `AE_AGENT_ID`, etc.) use `/w`
///   (WSL → Win32 export).
pub fn build_wslenv_for_windows_child(env_map: &BTreeMap<String, String>) -> String {
    let mut entries: Vec<String> = Vec::new();
    for key in PATH_ENV_KEYS {
        if env_map.get(*key).map(|v| !v.is_empty()).unwrap_or(false) {
            entries.push(format!("{key}/p"));
        }
    }
    for key in BIDIR_ENV_KEYS {
        if env_map.get(*key).map(|v| !v.is_empty()).unwrap_or(false) {
            entries.push((*key).to_string());
        }
    }
    for key in VALUE_ENV_KEYS {
        if env_map.get(*key).map(|v| !v.is_empty()).unwrap_or(false) {
            entries.push(format!("{key}/w"));
        }
    }
    entries.join(":")
}

/// Build the `WSLENV` string to forward isolated MetroDeck env vars from **Windows → WSL**.
///
/// - Path vars use `/p/u` (Win32 → WSL with automatic path translation).
/// - Non-path vars use `/u` (Win32 → WSL verbatim).
pub fn build_wslenv_for_wsl_child(env_map: &BTreeMap<String, String>) -> String {
    let mut entries: Vec<String> = Vec::new();
    for key in PATH_ENV_KEYS {
        if env_map.get(*key).map(|v| !v.is_empty()).unwrap_or(false) {
            entries.push(format!("{key}/p/u"));
        }
    }
    for key in BIDIR_ENV_KEYS.iter().chain(VALUE_ENV_KEYS.iter()) {
        if env_map.get(*key).map(|v| !v.is_empty()).unwrap_or(false) {
            entries.push(format!("{key}/u"));
        }
    }
    entries.join(":")
}

/// Produce a Windows-safe environment map to set on a Linux `tmux` / subprocess before spawning
/// a Windows `.exe` from WSL: keeps only safe keys + adds `WSLENV`, stripping Linux-only `HOME`,
/// `PATH`, and `GIT_CONFIG_*` shims that would break Windows binaries.
pub fn build_windows_interop_env(
    merged_linux_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in PATH_ENV_KEYS
        .iter()
        .chain(BIDIR_ENV_KEYS.iter())
        .chain(VALUE_ENV_KEYS.iter())
    {
        if let Some(val) = merged_linux_env.get(*key) {
            if !val.is_empty() {
                out.insert((*key).to_string(), val.clone());
            }
        }
    }
    let wslenv = build_wslenv_for_windows_child(&out);
    if !wslenv.is_empty() {
        out.insert("WSLENV".into(), wslenv);
    }
    // Preserve host WSL interop pointers so nested `wsl.exe` / Windows `.exe` calls always work.
    for ptr in ["WSL_DISTRO_NAME", "WSL_INTEROP"] {
        if let Ok(v) = std::env::var(ptr) {
            if !v.is_empty() {
                out.insert(ptr.into(), v);
            }
        }
    }
    out
}

/// Wire Windows `git.exe` inside a WSL → Windows session to delegate HTTPS credentials back into
/// WSL's isolated `git-credential-ae` helper (which queries MetroDeck's JIT broker / Bitwarden
/// with zero plaintext on disk!) via `GIT_CONFIG_COUNT` forwarded through `WSLENV`.
pub fn attach_windows_git_credential_bridge(
    win_env: &mut BTreeMap<String, String>,
    helper_posix_path: &Path,
) {
    let Some(distro) = current_wsl_distro() else {
        return;
    };
    let helper_str = helper_posix_path.to_string_lossy();
    let pairs: [(&str, String); 7] = [
        ("GIT_CONFIG_COUNT", "3".into()),
        ("GIT_CONFIG_KEY_0", "credential.helper".into()),
        ("GIT_CONFIG_VALUE_0", String::new()),
        ("GIT_CONFIG_KEY_1", "credential.helper".into()),
        (
            "GIT_CONFIG_VALUE_1",
            format!("!wsl.exe -d {distro} -- {helper_str}"),
        ),
        ("GIT_CONFIG_KEY_2", "safe.directory".into()),
        ("GIT_CONFIG_VALUE_2", "*".into()),
    ];
    let mut wslenv = win_env.get("WSLENV").cloned().unwrap_or_default();
    for (k, v) in pairs {
        win_env.insert(k.to_string(), v);
        let entry = format!("{k}/w");
        if !wslenv.split(':').any(|p| p == entry) {
            if !wslenv.is_empty() {
                wslenv.push(':');
            }
            wslenv.push_str(&entry);
        }
    }
    win_env.insert("WSLENV".into(), wslenv);
}

/// Find PowerShell executable accessible from WSL (`/mnt/c/.../pwsh.exe` or `powershell.exe`).
pub fn find_windows_powershell_from_wsl() -> Option<PathBuf> {
    if !is_running_in_wsl() {
        return None;
    }
    for candidate in [
        "/mnt/c/Program Files/PowerShell/7/pwsh.exe",
        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
    ] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    which_in_path("pwsh.exe").or_else(|| which_in_path("powershell.exe"))
}

fn which_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Probe Windows installed CLI paths (`claude`, `agy`, `codex`, `git`, `pwsh`, `powershell`)
/// in a single fast PowerShell invocation.
fn probe_windows_clis_from_wsl() -> BTreeMap<String, Option<String>> {
    let mut map = BTreeMap::new();
    for k in ["claude", "agy", "codex", "git", "pwsh", "powershell"] {
        map.insert(k.to_string(), None);
    }
    let Some(ps) = find_windows_powershell_from_wsl() else {
        return map;
    };

    let script = r#"
$names = @('claude','agy','codex','git','pwsh','powershell')
foreach ($n in $names) {
  $cmd = Get-Command $n -ErrorAction SilentlyContinue
  if ($cmd -and $cmd.Source) {
    Write-Output "$n=$($cmd.Source)"
  }
}
"#;

    let out = std::process::Command::new(&ps)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-Command",
            script,
        ])
        .stdin(Stdio::null())
        .output();

    if let Ok(out) = out {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines() {
                if let Some((k, v)) = line.trim().split_once('=') {
                    let v = v.trim();
                    if !v.is_empty() && map.contains_key(k) {
                        map.insert(k.to_string(), Some(v.to_string()));
                    }
                }
            }
        }
    }
    map
}

/// Check whether WSL is actually enabled and operational on a native Windows host.
/// Running `wsl.exe -l -q` alone is not enough because `C:\Windows\System32\wsl.exe`
/// exists as a stub on Windows even when the WSL feature is disabled.
#[cfg(target_os = "windows")]
fn is_wsl_enabled_on_windows() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("wsl.exe")
        .arg("--status")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn is_wsl_enabled_on_windows() -> bool {
    true
}

fn is_usable_wsl_distro_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "docker-desktop"
        || lower == "docker-desktop-data"
        || lower.starts_with("docker-desktop")
        || lower.contains("windows subsystem")
        || lower.contains("no installed distributions")
        || lower.contains("wsl --install")
        || lower.contains("error code")
        || trimmed.contains(':')
    {
        return false;
    }
    true
}

/// Discover installed, usable WSL distros via `wsl.exe -l -q` (works from both Windows and WSL!).
/// On native Windows, verifies WSL is actually enabled (`wsl.exe --status`) first.
pub fn discover_wsl_distros() -> Vec<String> {
    if cfg!(target_os = "windows") && !is_wsl_enabled_on_windows() {
        return Vec::new();
    }

    let wsl_bin: Option<PathBuf> = if cfg!(target_os = "windows") {
        Some(PathBuf::from("wsl.exe"))
    } else if is_running_in_wsl() {
        let p = PathBuf::from("/mnt/c/Windows/System32/wsl.exe");
        if p.is_file() {
            Some(p)
        } else {
            which_in_path("wsl.exe")
        }
    } else {
        None
    };

    let mut distros = Vec::new();
    if let Some(bin) = wsl_bin {
        let mut cmd = std::process::Command::new(&bin);
        cmd.args(["-l", "-q"]).stdin(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                // `wsl.exe -l -q` outputs UTF-16LE on Windows; decode cleanly.
                let cleaned: String = if out.stdout.len() >= 2
                    && out.stdout.iter().skip(1).step_by(2).any(|&b| b == 0)
                {
                    let u16s: Vec<u16> = out
                        .stdout
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    String::from_utf16_lossy(&u16s)
                } else {
                    String::from_utf8_lossy(&out.stdout).into_owned()
                };
                for line in cleaned.lines() {
                    let name = line.trim().trim_start_matches('\u{feff}').trim();
                    if is_usable_wsl_distro_name(name) && !distros.iter().any(|d| d == name) {
                        distros.push(name.to_string());
                    }
                }
            }
        }
    }

    if distros.is_empty() {
        if let Some(cur) = current_wsl_distro() {
            if is_usable_wsl_distro_name(&cur) {
                distros.push(cur);
            }
        }
    }
    distros
}

/// Resolve a Windows executable for an `AgentRuntime` when launching a Windows session from WSL.
/// Returns `(linux_invocable_path, windows_display_path)` when installed on Windows.
pub fn resolve_windows_runtime_binary_from_wsl(runtime: &AgentRuntime) -> Option<(PathBuf, String)> {
    let cli_name = match runtime {
        AgentRuntime::Claude => "claude",
        AgentRuntime::Agy => "agy",
        AgentRuntime::Codex => "codex",
        AgentRuntime::Custom(bin) => bin.trim(),
    };
    if cli_name.is_empty() {
        return None;
    }

    // Check cached capability map first for standard CLIs
    let caps = detect_environment_capabilities();
    if let Some(Some(win_path)) = caps.windows_clis.get(cli_name) {
        let posix = PathBuf::from(windows_to_wsl_path(win_path));
        if posix.is_file() {
            return Some((posix, win_path.clone()));
        }
    }

    // Direct lookup via PowerShell `Get-Command` for custom or freshly installed binaries
    let ps = find_windows_powershell_from_wsl()?;
    let safe_name: String = cli_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    if safe_name.is_empty() {
        return None;
    }
    let out = std::process::Command::new(&ps)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-Command",
            &format!("(Get-Command '{safe_name}' -ErrorAction SilentlyContinue).Source"),
        ])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let win_path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if win_path.is_empty() {
        return None;
    }
    let posix = PathBuf::from(windows_to_wsl_path(&win_path));
    if posix.is_file() {
        Some((posix, win_path))
    } else {
        None
    }
}

/// Write a Windows-compatible `--mcp-config` JSON file that bridges Windows `claude.exe` back
/// into WSL's `ae-daemon --mcp` stdio server via `wsl.exe -d <distro> -- <daemon_exe> --mcp`.
pub fn write_windows_mcp_config_from_wsl(
    profile_dir: &Path,
    agent_id: &str,
    daemon_exe_posix: &str,
    mcp_env: &serde_json::Map<String, Value>,
) -> Option<PathBuf> {
    let distro = current_wsl_distro()?;
    let safe_id: String = agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let per_session_path = profile_dir.join(format!("mcp-{safe_id}-win.json"));

    let mut env_obj = mcp_env.clone();
    // Tell Windows `wsl.exe` to forward all AE_* env vars into the WSL `ae-daemon --mcp` process!
    let mut wslenv_parts = Vec::new();
    for k in mcp_env.keys() {
        wslenv_parts.push(format!("{k}/u"));
    }
    env_obj.insert("WSLENV".into(), json!(wslenv_parts.join(":")));

    let doc = json!({
        "mcpServers": {
            "metrodeck": {
                "command": "wsl.exe",
                "args": ["-d", distro, "--", daemon_exe_posix, "--mcp"],
                "env": env_obj,
            }
        }
    });

    if let Ok(text) = serde_json::to_string_pretty(&doc) {
        if std::fs::write(&per_session_path, text).is_ok() {
            return Some(per_session_path);
        }
    }
    None
}

/// Cached environment capability probe (30s TTL so UI refreshes stay snappy).
pub fn detect_environment_capabilities() -> HostEnvironmentCapabilities {
    static CACHE: OnceLock<Mutex<Option<(Instant, HostEnvironmentCapabilities)>>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some((at, ref cached)) = *guard {
            if at.elapsed() < Duration::from_secs(30) {
                return cached.clone();
            }
        }
    }

    let fresh = probe_environment_capabilities_uncached();
    if let Ok(mut guard) = lock.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

fn probe_local_clis(names: &[&str]) -> BTreeMap<String, Option<String>> {
    let mut map = BTreeMap::new();
    for name in names {
        let found = crate::integrations::resolve_binary_in_path(name, None)
            .map(|p| p.to_string_lossy().into_owned());
        map.insert((*name).to_string(), found);
    }
    map
}

fn probe_wsl_clis_from_windows(distro: Option<&str>) -> BTreeMap<String, Option<String>> {
    let mut map = BTreeMap::new();
    for k in ["claude", "agy", "codex", "git"] {
        map.insert(k.to_string(), None);
    }
    #[cfg(target_os = "windows")]
    {
        let script = r#"export PATH="$HOME/.local/bin:$HOME/.npm-global/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:$PATH"; for n in claude agy codex git; do p=$(command -v "$n" 2>/dev/null || true); if [ -n "$p" ]; then printf '%s=%s\n' "$n" "$p"; fi; done"#;
        let mut cmd = std::process::Command::new("wsl.exe");
        if let Some(d) = distro.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["-d", d]);
        }
        cmd.args(["--", "sh", "-lc", script]).stdin(Stdio::null());
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some((k, v)) = line.split_once('=') {
                        let key = k.trim();
                        let val = v.trim();
                        if map.contains_key(key) && !val.is_empty() {
                            map.insert(key.to_string(), Some(val.to_string()));
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = distro;
    map
}

fn probe_environment_capabilities_uncached() -> HostEnvironmentCapabilities {
    let daemon_os = detect_daemon_os().to_string();
    let current_distro = current_wsl_distro();

    let (windows_interop_available, windows_shell, windows_clis) = if daemon_os == "wsl" {
        let shell = find_windows_powershell_from_wsl().map(|p| p.to_string_lossy().into_owned());
        let clis = probe_windows_clis_from_wsl();
        (shell.is_some(), shell, clis)
    } else if daemon_os == "windows" {
        let shell = which_in_path("pwsh.exe")
            .or_else(|| which_in_path("powershell.exe"))
            .map(|p| p.to_string_lossy().into_owned());
        let clis = probe_local_clis(&["claude", "agy", "codex", "git", "pwsh", "powershell"]);
        (true, shell, clis)
    } else {
        (false, None, BTreeMap::new())
    };

    let wsl_distros = if daemon_os == "wsl" || daemon_os == "windows" {
        discover_wsl_distros()
    } else {
        Vec::new()
    };
    let wsl_available = daemon_os == "wsl" || !wsl_distros.is_empty();
    let wsl_clis = if daemon_os == "wsl" {
        probe_local_clis(&["claude", "agy", "codex", "git"])
    } else if daemon_os == "windows" && wsl_available {
        probe_wsl_clis_from_windows(wsl_distros.first().map(String::as_str))
    } else {
        BTreeMap::new()
    };

    let mut supported_targets = vec![SessionExecutionTarget::Native];
    if wsl_available {
        supported_targets.push(SessionExecutionTarget::Wsl);
    }
    if windows_interop_available {
        supported_targets.push(SessionExecutionTarget::Windows);
    }

    HostEnvironmentCapabilities {
        daemon_os,
        current_wsl_distro: current_distro,
        windows_interop_available,
        windows_shell,
        windows_clis,
        wsl_clis,
        wsl_available,
        wsl_distros,
        supported_targets,
    }
}

/// `GET /api/v1/system/environments` — report host OS, WSL distros, and Windows interop CLIs.
pub async fn api_system_environments() -> Json<Value> {
    let caps = tokio::task::spawn_blocking(detect_environment_capabilities)
        .await
        .unwrap_or_else(|_| probe_environment_capabilities_uncached());
    Json(json!({
        "ok": true,
        "environments": caps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_paths_bidirectionally_between_wsl_and_windows() {
        assert_eq!(
            linux_to_windows_path("/mnt/m/Development/home/metrodeck/main"),
            r"M:\Development\home\metrodeck\main"
        );
        assert_eq!(linux_to_windows_path("/mnt/c"), r"C:\");
        assert_eq!(
            windows_to_wsl_path(r"M:\Development\home\metrodeck\main"),
            "/mnt/m/Development/home/metrodeck/main"
        );
        assert_eq!(
            windows_to_wsl_path("C:/Users/alice/.local/bin/claude.exe"),
            "/mnt/c/Users/alice/.local/bin/claude.exe"
        );
        assert_eq!(
            windows_to_wsl_path(r"\\wsl.localhost\Ubuntu\home\alice\repo"),
            "/home/alice/repo"
        );
        assert_eq!(
            windows_to_wsl_path(r"\\wsl$\Ubuntu\tmp\foo"),
            "/tmp/foo"
        );
    }

    #[test]
    fn builds_directional_wslenv_correctly() {
        let mut env = BTreeMap::new();
        env.insert("CLAUDE_CONFIG_DIR".into(), "/mnt/m/creds/claude".into());
        env.insert("ANTHROPIC_API_KEY".into(), "sk-test".into());
        env.insert("AE_AGENT_ID".into(), "agt-1".into());
        env.insert("AE_DAEMON_URL".into(), "http://127.0.0.1:8420".into());
        env.insert("AE_GIT_BROKER_TOKEN".into(), "broker-tok-123".into());
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        env.insert("HOME".into(), "/tmp/isolated".into());

        // WSL -> Windows uses `/p` for paths, bidirectional (no flag) for broker URL/token,
        // and `/w` for one-way values, excluding Linux PATH/HOME.
        let to_win = build_wslenv_for_windows_child(&env);
        assert!(to_win.contains("CLAUDE_CONFIG_DIR/p"));
        assert!(to_win.contains("ANTHROPIC_API_KEY/w"));
        assert!(to_win.contains("AE_AGENT_ID/w"));
        assert!(to_win.split(':').any(|e| e == "AE_DAEMON_URL"));
        assert!(to_win.split(':').any(|e| e == "AE_GIT_BROKER_TOKEN"));
        assert!(!to_win.contains("PATH"));
        assert!(!to_win.contains("HOME"));

        // Windows -> WSL uses `/p/u` for paths and `/u` for non-path values.
        let to_wsl = build_wslenv_for_wsl_child(&env);
        assert!(to_wsl.contains("CLAUDE_CONFIG_DIR/p/u"));
        assert!(to_wsl.contains("ANTHROPIC_API_KEY/u"));
        assert!(to_wsl.contains("AE_AGENT_ID/u"));
        assert!(to_wsl.contains("AE_GIT_BROKER_TOKEN/u"));
    }
}
