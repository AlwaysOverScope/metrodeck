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
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "DISABLE_TELEMETRY",
    "DISABLE_ERROR_REPORTING",
    "DISABLE_BUG_COMMAND",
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

fn build_windows_git_credential_helper_value(
    distro: &str,
    helper_str: &str,
) -> Option<String> {
    let quoted_distro = crate::infra_registry::shell_single_quote(distro).ok()?;
    let quoted_helper = crate::infra_registry::shell_single_quote(helper_str).ok()?;
    Some(format!("!wsl.exe -d {quoted_distro} --exec {quoted_helper}"))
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
    let Some(helper_value) = build_windows_git_credential_helper_value(&distro, &helper_str) else {
        return;
    };
    let pairs: [(&str, String); 7] = [
        ("GIT_CONFIG_COUNT", "3".into()),
        ("GIT_CONFIG_KEY_0", "credential.helper".into()),
        ("GIT_CONFIG_VALUE_0", String::new()),
        ("GIT_CONFIG_KEY_1", "credential.helper".into()),
        ("GIT_CONFIG_VALUE_1", helper_value),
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

/// Rich PATH bootstrap used when invoking WSL commands from Windows so version-managed CLIs
/// (`nvm`, `fnm`, `volta`, `bun`, `cargo`, `~/.local/bin`, `~/.npm-global/bin`) are always found.
pub const WSL_PATH_BOOTSTRAP: &str = r#"for d in "$HOME/.gemini/antigravity-cli/bin" "$HOME/.local/bin" "$HOME/.npm-global/bin" "$HOME/.cargo/bin" "$HOME/.bun/bin" "$HOME/.volta/bin" "$HOME/.local/share/fnm/aliases/default/bin" "$HOME/.local/share/pnpm" "$HOME/.asdf/shims" "$HOME/.local/share/mise/shims" "$HOME/bin" /usr/local/bin /usr/bin /bin; do [ -d "$d" ] && case ":$PATH:" in *":$d:"*) ;; *) PATH="$d:$PATH" ;; esac; done; if [ -d "$HOME/.nvm/versions/node" ]; then nvm_latest=$(ls -1d "$HOME/.nvm/versions/node"/*/bin 2>/dev/null | sort -V | tail -n 1); [ -n "$nvm_latest" ] && case ":$PATH:" in *":$nvm_latest:"*) ;; *) PATH="$nvm_latest:$PATH" ;; esac; fi; export PATH"#;

/// Resolve `wsl.exe` reliably on both native Windows (`C:\Windows\System32\wsl.exe`) and WSL.
pub fn resolve_wsl_exe() -> Option<PathBuf> {
    if cfg!(target_os = "windows") {
        if let Ok(sysroot) = std::env::var("SystemRoot") {
            let candidate = PathBuf::from(sysroot).join("System32").join("wsl.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let default_win = PathBuf::from(r"C:\Windows\System32\wsl.exe");
        if default_win.is_file() {
            return Some(default_win);
        }
        return which_in_path("wsl.exe").or_else(|| Some(PathBuf::from("wsl.exe")));
    }
    if is_running_in_wsl() {
        let p = PathBuf::from("/mnt/c/Windows/System32/wsl.exe");
        if p.is_file() {
            return Some(p);
        }
        return which_in_path("wsl.exe");
    }
    None
}

fn non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 2)
        .unwrap_or(false)
}

fn file_contains_str(path: &Path, needle: &str) -> bool {
    std::fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

/// Detect whether native host CLI login credentials exist under `home_dir` (boolean only; never
/// reads or exposes secret contents).
pub(crate) fn probe_local_cli_auth_in_home(home_dir: Option<&Path>) -> BTreeMap<String, bool> {
    let mut auth = BTreeMap::new();
    let claude_env = std::env::var("ANTHROPIC_API_KEY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let gemini_env = std::env::var("GEMINI_API_KEY")
        .or_else(|_| std::env::var("GOOGLE_API_KEY"))
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let codex_env = std::env::var("OPENAI_API_KEY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);

    let (claude_disk, agy_disk, codex_disk) = if let Some(home) = home_dir {
        let claude_ok = non_empty_file(&home.join(".claude").join(".credentials.json"))
            || non_empty_file(&home.join(".config").join("claude").join(".credentials.json"))
            || file_contains_str(&home.join(".claude.json"), "\"oauthAccount\"");
        let agy_ok = non_empty_file(
            &home
                .join(".gemini")
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
        ) || non_empty_file(&home.join(".gemini").join("oauth_creds.json"))
            || file_contains_str(&home.join(".gemini").join("google_accounts.json"), "@")
            || non_empty_file(&home.join(".config").join("agy").join("credentials.json"));
        let codex_ok = non_empty_file(&home.join(".codex").join("auth.json"));
        (claude_ok, agy_ok, codex_ok)
    } else {
        (false, false, false)
    };

    auth.insert("claude".into(), claude_env || claude_disk);
    auth.insert("agy".into(), gemini_env || agy_disk);
    auth.insert("codex".into(), codex_env || codex_disk);
    auth
}

fn current_user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

const INTEROP_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const ENV_CAPABILITIES_CACHE_TTL: Duration = Duration::from_secs(300);

/// Run a synchronous interop probe subprocess (`wsl.exe`, `powershell.exe`, `pwsh.exe`) with a
/// hard upper-bound timeout. Drains stdout/stderr on background threads so pipe buffers can never
/// deadlock, and immediately kills + reaps the child if the timeout expires.
fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout_handle = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(st) => break st,
            None => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "interop probe subprocess timed out",
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(25)));
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Probe Windows installed CLI paths (`claude`, `agy`, `codex`, `git`, `pwsh`, `powershell`)
/// and native Windows CLI login presence (`claude`, `agy`, `codex`) in a single PowerShell call.
fn probe_windows_clis_and_auth_from_wsl() -> (BTreeMap<String, Option<String>>, BTreeMap<String, bool>) {
    let mut map = BTreeMap::new();
    for k in ["claude", "agy", "codex", "git", "pwsh", "powershell"] {
        map.insert(k.to_string(), None);
    }
    let mut auth = BTreeMap::new();
    for k in ["claude", "agy", "codex"] {
        auth.insert(k.to_string(), false);
    }
    let Some(ps) = find_windows_powershell_from_wsl() else {
        return (map, auth);
    };

    let script = r#"
$names = @('claude','agy','codex','git','pwsh','powershell')
foreach ($n in $names) {
  $cmd = Get-Command $n -ErrorAction SilentlyContinue
  if ($cmd -and $cmd.Source) {
    Write-Output "cli:$n=$($cmd.Source)"
  }
}
$h = $env:USERPROFILE
$claudeOk = ($env:ANTHROPIC_API_KEY -and $env:ANTHROPIC_API_KEY.Trim().Length -gt 0) `
  -or (Test-Path "$h\.claude\.credentials.json") `
  -or ((Test-Path "$h\.claude.json") -and (Select-String -Path "$h\.claude.json" -SimpleMatch '"oauthAccount"' -Quiet -ErrorAction SilentlyContinue))
$agyOk = ($env:GEMINI_API_KEY -and $env:GEMINI_API_KEY.Trim().Length -gt 0) `
  -or ($env:GOOGLE_API_KEY -and $env:GOOGLE_API_KEY.Trim().Length -gt 0) `
  -or (Test-Path "$h\.gemini\antigravity-cli\antigravity-oauth-token") `
  -or (Test-Path "$h\.gemini\oauth_creds.json") `
  -or ((Test-Path "$h\.gemini\google_accounts.json") -and (Select-String -Path "$h\.gemini\google_accounts.json" -SimpleMatch '@' -Quiet -ErrorAction SilentlyContinue))
$codexOk = ($env:OPENAI_API_KEY -and $env:OPENAI_API_KEY.Trim().Length -gt 0) `
  -or (Test-Path "$h\.codex\auth.json")
Write-Output ("auth:claude=" + ($(if ($claudeOk) { '1' } else { '0' })))
Write-Output ("auth:agy=" + ($(if ($agyOk) { '1' } else { '0' })))
Write-Output ("auth:codex=" + ($(if ($codexOk) { '1' } else { '0' })))
"#;

    let mut ps_cmd = std::process::Command::new(&ps);
    ps_cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-InputFormat",
        "None",
        "-Command",
        script,
    ]);
    let out = run_command_with_timeout(&mut ps_cmd, INTEROP_PROBE_TIMEOUT);

    if let Ok(out) = out {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("cli:") {
                    if let Some((k, v)) = rest.split_once('=') {
                        let v = v.trim();
                        if !v.is_empty() && map.contains_key(k) {
                            map.insert(k.to_string(), Some(v.to_string()));
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("auth:") {
                    if let Some((k, v)) = rest.split_once('=') {
                        if auth.contains_key(k) {
                            auth.insert(k.to_string(), v.trim() == "1");
                        }
                    }
                }
            }
        }
    }
    (map, auth)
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

fn parse_wsl_list_output(stdout: &[u8]) -> Vec<String> {
    // `wsl.exe -l -q` outputs UTF-16LE on Windows; decode cleanly.
    let cleaned: String = if stdout.len() >= 2 && stdout.iter().skip(1).step_by(2).any(|&b| b == 0) {
        let u16s: Vec<u16> = stdout
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(stdout).into_owned()
    };
    let mut distros = Vec::new();
    for line in cleaned.lines() {
        let name = line.trim().trim_start_matches('\u{feff}').trim();
        if is_usable_wsl_distro_name(name) && !distros.iter().any(|d| d == name) {
            distros.push(name.to_string());
        }
    }
    distros
}

fn query_wsl_distros_with_args(args: &[&str]) -> Vec<String> {
    let Some(bin) = resolve_wsl_exe() else {
        return Vec::new();
    };
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(args);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match run_command_with_timeout(&mut cmd, INTEROP_PROBE_TIMEOUT) {
        Ok(out) if out.status.success() => parse_wsl_list_output(&out.stdout),
        _ => Vec::new(),
    }
}

/// Discover currently running WSL distros via `wsl.exe -l --running -q` with a 3s hard timeout.
/// Used on Windows before passive CLI probes so we NEVER cold-boot a stopped WSL2 VM.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn discover_running_wsl_distros() -> Vec<String> {
    query_wsl_distros_with_args(&["-l", "--running", "-q"])
}

/// Discover installed, usable WSL distros via `wsl.exe -l -q` (works from both Windows and WSL!).
/// Directly parses `wsl.exe -l -q` and filters out stub/error lines instead of bailing on
/// `wsl.exe --status`, which can return non-zero on valid Windows WSL installations.
pub fn discover_wsl_distros() -> Vec<String> {
    let mut distros = query_wsl_distros_with_args(&["-l", "-q"]);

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
    let mut ps_cmd = std::process::Command::new(&ps);
    ps_cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-InputFormat",
        "None",
        "-Command",
        &format!("(Get-Command '{safe_name}' -ErrorAction SilentlyContinue).Source"),
    ]);
    let out = run_command_with_timeout(&mut ps_cmd, INTEROP_PROBE_TIMEOUT).ok()?;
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
                "args": ["-d", distro, "--exec", daemon_exe_posix, "--mcp"],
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

/// Cached environment capability probe (300s TTL with single-flight protection so concurrent
/// requests never stampede `wsl.exe` / `powershell.exe`).
pub fn detect_environment_capabilities() -> HostEnvironmentCapabilities {
    static CACHE: OnceLock<Mutex<Option<(Instant, HostEnvironmentCapabilities)>>> = OnceLock::new();
    static PROBE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((at, ref cached)) = *guard {
            if at.elapsed() < ENV_CAPABILITIES_CACHE_TTL {
                return cached.clone();
            }
        }
    }

    // Single-flight guard: only one thread runs the subprocess probes while peers reuse the result.
    let _probe_guard = PROBE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Ok(guard) = cache.lock() {
        if let Some((at, ref cached)) = *guard {
            if at.elapsed() < ENV_CAPABILITIES_CACHE_TTL {
                return cached.clone();
            }
        }
    }

    let fresh = probe_environment_capabilities_uncached();
    if let Ok(mut guard) = cache.lock() {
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

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_wsl_cli_and_auth_probe(
    output: &str,
    clis: &mut BTreeMap<String, Option<String>>,
    auth: &mut BTreeMap<String, bool>,
) {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("cli:") {
            if let Some((k, v)) = rest.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if clis.contains_key(key) && !val.is_empty() {
                    clis.insert(key.to_string(), Some(val.to_string()));
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("auth:") {
            if let Some((k, v)) = rest.split_once('=') {
                let key = k.trim();
                if auth.contains_key(key) {
                    auth.insert(key.to_string(), v.trim() == "1");
                }
            }
        }
    }
}

fn probe_wsl_clis_and_auth_from_windows(
    distro: Option<&str>,
) -> (BTreeMap<String, Option<String>>, BTreeMap<String, bool>) {
    let mut clis = BTreeMap::new();
    for k in ["claude", "agy", "codex", "git"] {
        clis.insert(k.to_string(), None);
    }
    let mut auth = BTreeMap::new();
    for k in ["claude", "agy", "codex"] {
        auth.insert(k.to_string(), false);
    }
    #[cfg(target_os = "windows")]
    {
        // Never cold-boot a stopped WSL2 VM during a passive capability probe:
        // verify the target distro (or any installed distro) is already running first.
        let running = discover_running_wsl_distros();
        let running_target = match distro.map(str::trim).filter(|s| !s.is_empty()) {
            Some(requested) => running
                .iter()
                .find(|r| r.eq_ignore_ascii_case(requested))
                .cloned(),
            None => running.into_iter().next(),
        };
        let Some(active_distro) = running_target else {
            return (clis, auth);
        };

        let script = format!(
            r#"{bootstrap}; for n in claude agy codex git; do p=$(command -v "$n" 2>/dev/null || true); if [ -n "$p" ]; then printf 'cli:%s=%s\n' "$n" "$p"; fi; done; claude_ok=0; if [ -n "${{ANTHROPIC_API_KEY:-}}" ] || [ -s "$HOME/.claude/.credentials.json" ] || [ -s "$HOME/.config/claude/.credentials.json" ] || grep -q '"oauthAccount"' "$HOME/.claude.json" 2>/dev/null; then claude_ok=1; fi; agy_ok=0; if [ -n "${{GEMINI_API_KEY:-}}" ] || [ -n "${{GOOGLE_API_KEY:-}}" ] || [ -s "$HOME/.gemini/antigravity-cli/antigravity-oauth-token" ] || [ -s "$HOME/.gemini/oauth_creds.json" ] || [ -s "$HOME/.config/agy/credentials.json" ] || grep -q '@' "$HOME/.gemini/google_accounts.json" 2>/dev/null; then agy_ok=1; fi; codex_ok=0; if [ -n "${{OPENAI_API_KEY:-}}" ] || [ -s "$HOME/.codex/auth.json" ]; then codex_ok=1; fi; printf 'auth:claude=%s\nauth:agy=%s\nauth:codex=%s\n' "$claude_ok" "$agy_ok" "$codex_ok""#,
            bootstrap = WSL_PATH_BOOTSTRAP,
        );
        let wsl_bin = resolve_wsl_exe().unwrap_or_else(|| PathBuf::from("wsl.exe"));
        let mut cmd = std::process::Command::new(wsl_bin);
        cmd.args(["-d", active_distro.as_str(), "--exec", "sh", "-lc", &script]);
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(out) = run_command_with_timeout(&mut cmd, INTEROP_PROBE_TIMEOUT) {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                parse_wsl_cli_and_auth_probe(&text, &mut clis, &mut auth);
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = distro;
    (clis, auth)
}

/// Returns `true` when the native host OS (or targeted WSL / Windows cross-boundary environment)
/// already has local CLI login credentials for `runtime`, allowing MetroDeck to spawn sessions
/// without requiring a duplicate isolated sign-in.
pub fn has_host_cli_auth_for_target(
    runtime: &AgentRuntime,
    target: SessionExecutionTarget,
) -> bool {
    let key = match runtime {
        AgentRuntime::Claude => "claude",
        AgentRuntime::Agy => "agy",
        AgentRuntime::Codex => "codex",
        AgentRuntime::Custom(_) => return true,
    };
    let caps = detect_environment_capabilities();
    if is_cross_to_windows(target) {
        return caps.windows_cli_auth.get(key).copied().unwrap_or(false);
    }
    if is_cross_to_wsl(target) {
        return caps.wsl_cli_auth.get(key).copied().unwrap_or(false);
    }
    if caps.daemon_os == "windows" {
        return caps
            .windows_cli_auth
            .get(key)
            .or_else(|| caps.local_cli_auth.get(key))
            .copied()
            .unwrap_or(false);
    }
    if caps.daemon_os == "wsl" {
        return caps
            .wsl_cli_auth
            .get(key)
            .or_else(|| caps.local_cli_auth.get(key))
            .copied()
            .unwrap_or(false);
    }
    caps.local_cli_auth.get(key).copied().unwrap_or(false)
}

fn probe_environment_capabilities_uncached() -> HostEnvironmentCapabilities {
    let daemon_os = detect_daemon_os().to_string();
    let current_distro = current_wsl_distro();
    let local_home = current_user_home_dir();
    let local_cli_auth = probe_local_cli_auth_in_home(local_home.as_deref());

    let (windows_interop_available, windows_shell, windows_clis, windows_cli_auth) =
        if daemon_os == "wsl" {
            let shell =
                find_windows_powershell_from_wsl().map(|p| p.to_string_lossy().into_owned());
            let (clis, auth) = probe_windows_clis_and_auth_from_wsl();
            (shell.is_some(), shell, clis, auth)
        } else if daemon_os == "windows" {
            let shell = which_in_path("pwsh.exe")
                .or_else(|| which_in_path("powershell.exe"))
                .map(|p| p.to_string_lossy().into_owned());
            let clis = probe_local_clis(&["claude", "agy", "codex", "git", "pwsh", "powershell"]);
            (true, shell, clis, local_cli_auth.clone())
        } else {
            (false, None, BTreeMap::new(), BTreeMap::new())
        };

    let wsl_distros = if daemon_os == "wsl" || daemon_os == "windows" {
        discover_wsl_distros()
    } else {
        Vec::new()
    };
    let wsl_available = daemon_os == "wsl" || !wsl_distros.is_empty();
    let (wsl_clis, wsl_cli_auth) = if daemon_os == "wsl" {
        (
            probe_local_clis(&["claude", "agy", "codex", "git"]),
            local_cli_auth.clone(),
        )
    } else if daemon_os == "windows" && wsl_available {
        // Only passively probe a distro that is already running (never cold-boot a stopped WSL2 VM).
        let running = discover_running_wsl_distros();
        let active_distro = wsl_distros
            .iter()
            .find(|d| running.iter().any(|r| r.eq_ignore_ascii_case(d)))
            .or_else(|| running.first())
            .map(String::as_str);
        if let Some(d) = active_distro {
            probe_wsl_clis_and_auth_from_windows(Some(d))
        } else {
            (BTreeMap::new(), BTreeMap::new())
        }
    } else {
        (BTreeMap::new(), BTreeMap::new())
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
        windows_cli_auth,
        wsl_cli_auth,
        local_cli_auth,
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

    #[test]
    fn probes_native_host_cli_auth_files_and_wsl_probe_output() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-interop-auth-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let empty_auth = probe_local_cli_auth_in_home(Some(&tmp));
        // Only check disk-absent behavior when env keys aren't set in the test runner
        if std::env::var("ANTHROPIC_API_KEY").unwrap_or_default().trim().is_empty() {
            assert_eq!(empty_auth.get("claude"), Some(&false));
        }
        if std::env::var("GEMINI_API_KEY").unwrap_or_default().trim().is_empty()
            && std::env::var("GOOGLE_API_KEY").unwrap_or_default().trim().is_empty()
        {
            assert_eq!(empty_auth.get("agy"), Some(&false));
        }

        // Windows Keychain / Credential Manager style: `.claude.json` contains oauthAccount
        std::fs::write(
            tmp.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"dev@example.com"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(tmp.join(".gemini").join("antigravity-cli")).unwrap();
        std::fs::write(
            tmp.join(".gemini")
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
            "opaque-token-placeholder",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.join(".codex")).unwrap();
        std::fs::write(tmp.join(".codex").join("auth.json"), r#"{"token":"x"}"#).unwrap();

        let detected = probe_local_cli_auth_in_home(Some(&tmp));
        assert_eq!(detected.get("claude"), Some(&true));
        assert_eq!(detected.get("agy"), Some(&true));
        assert_eq!(detected.get("codex"), Some(&true));
        let _ = std::fs::remove_dir_all(&tmp);

        let mut clis = BTreeMap::from([
            ("claude".into(), None),
            ("agy".into(), None),
            ("codex".into(), None),
            ("git".into(), None),
        ]);
        let mut auth = BTreeMap::from([
            ("claude".into(), false),
            ("agy".into(), false),
            ("codex".into(), false),
        ]);
        parse_wsl_cli_and_auth_probe(
            "cli:claude=/home/u/.local/bin/claude\ncli:agy=/home/u/.local/bin/agy\nauth:claude=1\nauth:agy=1\nauth:codex=0\n",
            &mut clis,
            &mut auth,
        );
        assert_eq!(
            clis.get("claude").and_then(|v| v.as_deref()),
            Some("/home/u/.local/bin/claude")
        );
        assert_eq!(
            clis.get("agy").and_then(|v| v.as_deref()),
            Some("/home/u/.local/bin/agy")
        );
        assert_eq!(auth.get("claude"), Some(&true));
        assert_eq!(auth.get("agy"), Some(&true));
        assert_eq!(auth.get("codex"), Some(&false));
    }

    #[test]
    fn run_command_with_timeout_kills_hung_probe_promptly() {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
            c
        };
        let started = Instant::now();
        let err = run_command_with_timeout(&mut cmd, Duration::from_millis(120))
            .expect_err("hung interop probe must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "interop probe timeout took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn parses_wsl_list_utf16le_and_filters_stubs() {
        let utf16: Vec<u8> = "\u{feff}Ubuntu-22.04\r\ndocker-desktop\r\nUbuntu-22.04\r\nDebian\r\n"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(
            parse_wsl_list_output(&utf16),
            vec!["Ubuntu-22.04".to_string(), "Debian".to_string()]
        );
    }

    #[test]
    fn net_r7_m5_value_env_keys_forward_claude_telemetry_opt_out_flags() {
        for key in [
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "DISABLE_TELEMETRY",
            "DISABLE_ERROR_REPORTING",
            "DISABLE_BUG_COMMAND",
        ] {
            assert!(
                VALUE_ENV_KEYS.contains(&key),
                "VALUE_ENV_KEYS must include {key} so WSL/Windows interop preserves telemetry opt-outs"
            );
        }
    }

    #[test]
    fn windows_git_credential_bridge_shell_quotes_distro_and_helper_path() {
        let val = build_windows_git_credential_helper_value(
            "Ubuntu;id",
            "/tmp/my dir/it's-helper",
        )
        .expect("valid single-quoted command");
        assert_eq!(
            val,
            "!wsl.exe -d 'Ubuntu;id' --exec '/tmp/my dir/it'\\''s-helper'"
        );
        // Rejects newlines/NUL
        assert!(build_windows_git_credential_helper_value("Ubuntu\nid", "/bin/h").is_none());
        assert!(build_windows_git_credential_helper_value("Ubuntu", "/bin/h\0x").is_none());
    }
}
