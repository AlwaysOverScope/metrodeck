//! Persistent `tmux` session manager & live WebSocket PTY bridge (Clawtree-style Tmux Mode).
//!
//! Each managed agent session gets a persistent detached `tmux` session (`ae-<name>`).
//! Desktop/Web/Android UIs attach interactively over WebSocket (`GET /api/v1/agents/{id}/tmux/ws`)
//! via a real PTY running `tmux attach-session`, and operators can simultaneously attach from
//! any terminal via `tmux attach -t ae-<name>`.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use metrodeck_protocol::{
    AgentBackgroundActivity, AgentBackgroundShell, AgentRuntime, AgentSubagentInfo, EntityStatus,
    InteractivePromptInfo, SessionExecutionTarget, ToolAllowRule,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use futures_util::{SinkExt, StreamExt};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::state::AppState;

/// The `--model` value for a Claude CLI launch: the session's explicit model, else `default`.
///
/// Always passing one matters on resume: `claude --resume <id>` without `--model` keeps the model
/// the conversation started on, so a session would never move to a newer default after a CLI
/// update or settings change. `default` follows the user's configured default instead.
pub(crate) fn claude_model_arg(model: Option<&str>) -> &str {
    model.map(str::trim).filter(|m| !m.is_empty()).unwrap_or("default")
}

/// Derive a safe deterministic `tmux` session name for an agent entity.
/// Always keys off the unique `agent_id` (`<slug(name)>-<randomhash>`) so agents
/// with identical display names never collide on the same tmux session.
pub fn tmux_session_name(agent_id: &str, _label: Option<&str>) -> String {
    let clean: String = agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(44)
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "ae-agent".to_string()
    } else {
        format!("ae-{trimmed}")
    }
}

/// Returns `true` when `path` looks like a Cargo unit/integration test harness binary
/// (classic `.../deps/<name>-<16hex>[.exe]` OR newer Cargo `.../build/<pkg>/<16hex>/out/<name>-<16hex>[.exe]`),
/// and `false` for real `metrodeck-*` / `ae-*` production binaries (even when launched via `cargo run`).
pub(crate) fn is_cargo_test_binary_path(path: &std::path::Path) -> bool {
    let parent_name = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let parent_is_cargo_test_dir = parent_name.eq_ignore_ascii_case("deps")
        || parent_name.eq_ignore_ascii_case("out");
    if !parent_is_cargo_test_dir {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name);
    let low = stem.to_ascii_lowercase();
    if low == "metrodeck-daemon"
        || low == "ae-daemon"
        || low == "metrodeck-infra"
        || low == "metrodeck-pty"
        || low == "metrodeck-server"
    {
        return false;
    }
    let Some((_, suffix)) = stem.rsplit_once('-') else {
        return false;
    };
    suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Returns `true` when running inside `cargo test` (either unit tests compiled with `#[cfg(test)]`
/// OR integration tests in `tests/*.rs` that link `metrodeck_server` without `#[cfg(test)]`).
///
/// Unless `METRODECK_ALLOW_LIVE_TERMINAL_IN_TESTS=1` is explicitly set, Cargo test processes are
/// automatically isolated from the host's live `tmux` server and `metrodeck-pty` sidecar so
/// tests can never inject messages or spawn/kill sessions in the operator's live sessions.
pub(crate) fn is_cargo_test_binary() -> bool {
    if std::env::var("METRODECK_ALLOW_LIVE_TERMINAL_IN_TESTS")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
    {
        return false;
    }
    if cfg!(test) {
        return true;
    }
    static IS_TEST_BIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS_TEST_BIN.get_or_init(|| {
        if std::env::var_os("CARGO_TARGET_TMPDIR").is_some() {
            return true;
        }
        std::env::current_exe()
            .map(|p| is_cargo_test_binary_path(&p))
            .unwrap_or(false)
    })
}

fn default_isolated_test_tmux_socket() -> String {
    static TEST_SOCK: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEST_SOCK
        .get_or_init(|| {
            let sock = format!("metrodeck-test-{}", std::process::id());
            #[cfg(unix)]
            {
                extern "C" fn cleanup_test_tmux_server() {
                    let sock = format!("metrodeck-test-{}", std::process::id());
                    let _ = std::process::Command::new("tmux")
                        .args(["-L", &sock, "kill-server"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                unsafe {
                    libc::atexit(cleanup_test_tmux_server);
                }
            }
            sock
        })
        .clone()
}

/// Optional private tmux server socket (`AE_TMUX_SOCKET`, matching Clawtree's
/// `CLAWTREE_TMUX_SOCKET` pattern) so integration tests & crash simulations run completely
/// isolated from user tmux sessions.
///
/// Under `cargo test` (both `#[cfg(test)]` unit tests AND integration tests in `tests/*.rs`),
/// defaults to a per-process isolated socket (`metrodeck-test-<pid>`) with automatic
/// `kill-server` cleanup on exit so `cargo test` can never leak sessions or send keystrokes
/// into the host's default live tmux server.
pub fn tmux_socket_name() -> Option<String> {
    if let Some(explicit) = std::env::var("AE_TMUX_SOCKET")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(explicit);
    }
    if is_cargo_test_binary() {
        return Some(default_isolated_test_tmux_socket());
    }
    None
}

/// Shorthand for a native `tmux` subprocess command honoring `AE_TMUX_SOCKET`.
pub fn tmux_command() -> Command {
    tmux_command_for(SessionExecutionTarget::Native, None)
}

/// Build a `tmux` subprocess command, transparently routing through `wsl.exe [-d <distro>] -- tmux`
/// when a Windows-hosted daemon targets a WSL execution session, and honoring `AE_TMUX_SOCKET`.
pub fn tmux_command_for(target: SessionExecutionTarget, distro: Option<&str>) -> Command {
    let mut c = if crate::interop::is_cross_to_wsl(target) {
        let wsl_bin = crate::interop::resolve_wsl_exe()
            .unwrap_or_else(|| std::path::PathBuf::from("wsl.exe"));
        let mut cmd = Command::new(wsl_bin);
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x0800_0000);
        }
        if let Some(d) = distro.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["-d", d]);
        }
        cmd.args(["--exec", "tmux"]);
        cmd
    } else {
        Command::new("tmux")
    };
    if let Some(sock) = tmux_socket_name() {
        c.args(["-L", &sock]);
    }
    c
}

pub(crate) const TMUX_READ_TIMEOUT: Duration = Duration::from_millis(2000);
pub(crate) const TMUX_SETUP_TIMEOUT: Duration = Duration::from_secs(4);

/// Run a `tmux` (or `wsl.exe --exec tmux`) subprocess with a hard upper-bound timeout.
/// Sets `kill_on_drop(true)` so a wedged `tmux` or Windows `wsl.exe` child is terminated
/// immediately on timeout instead of hanging HTTP request handlers.
pub(crate) async fn run_tmux_output_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    cmd.kill_on_drop(true);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "tmux command timed out",
        )),
    }
}

/// Check if a native session currently lives in `metrodeck-pty`.
pub async fn is_session_in_pty(raw_target: &str, target: SessionExecutionTarget) -> bool {
    if target != SessionExecutionTarget::Native || !crate::pty_backend::is_pty_enabled_or_running()
    {
        return false;
    }
    crate::pty_backend::PtyPool::global()
        .has_session(raw_target)
        .await
}

/// Check ONLY legacy `tmux` (ignoring `metrodeck-pty`) — used by the migration engine.
pub async fn has_legacy_tmux_session_for(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> bool {
    let bare = crate::pty_backend::bare_session_name(session_name);
    let exact = format!("={bare}");
    let mut cmd = tmux_command_for(target, distro);
    cmd.args(["has-session", "-t", &exact]);
    run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Kill ONLY a legacy `tmux` session (never touching `metrodeck-pty`) — used by the migration
/// engine after atomically spawning and verifying the replacement session inside `metrodeck-pty`.
pub async fn kill_legacy_tmux_session_for(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> bool {
    let bare = crate::pty_backend::bare_session_name(session_name);
    mark_tmux_session_unconfigured(bare);
    let exact = format!("={bare}");
    let mut cmd = tmux_command_for(target, distro);
    cmd.args(["kill-session", "-t", &exact]);
    run_tmux_output_with_timeout(&mut cmd, TMUX_SETUP_TIMEOUT)
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Kill a persistent terminal session across BOTH `metrodeck-pty` (if running) and legacy `tmux`.
/// Returns `true` if a live session existed and was terminated on either backend.
pub async fn kill_session_for(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> bool {
    let bare = crate::pty_backend::bare_session_name(session_name);
    let mut killed = false;
    if target == SessionExecutionTarget::Native && crate::pty_backend::is_pty_enabled_or_running() {
        let existed = crate::pty_backend::PtyPool::global().has_session(bare).await;
        if crate::pty_backend::PtyPool::global().kill(bare).await.is_ok() && existed {
            killed = true;
        }
    }
    if kill_legacy_tmux_session_for(bare, target, distro).await {
        killed = true;
    }
    killed
}

/// Check whether a session exists (in `metrodeck-pty` OR legacy `tmux`) for a specific target.
pub async fn has_session_for(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> bool {
    if is_session_in_pty(session_name, target).await {
        return true;
    }
    has_legacy_tmux_session_for(session_name, target, distro).await
}

fn tmux_pty_attach_command(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> CommandBuilder {
    let mut cmd = if crate::interop::is_cross_to_wsl(target) {
        let wsl_bin = crate::interop::resolve_wsl_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "wsl.exe".to_string());
        let mut c = CommandBuilder::new(wsl_bin);
        if let Some(d) = distro.map(str::trim).filter(|s| !s.is_empty()) {
            c.arg("-d");
            c.arg(d);
        }
        c.arg("--exec");
        c.arg("tmux");
        c
    } else {
        CommandBuilder::new("tmux")
    };
    if let Some(sock) = tmux_socket_name() {
        cmd.arg("-L");
        cmd.arg(sock);
    }
    cmd.arg("attach-session");
    cmd.arg("-t");
    cmd.arg(format!("={session_name}"));
    cmd.env("TERM", "xterm-256color");
    cmd
}

fn format_attach_command(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> String {
    if crate::interop::is_cross_to_wsl(target) {
        if let Some(d) = distro.map(str::trim).filter(|s| !s.is_empty()) {
            return format!("wsl -d {d} -- tmux attach -t {session_name}");
        }
        return format!("wsl -- tmux attach -t {session_name}");
    }
    format!("tmux attach -t {session_name}")
}

/// Check whether a persistent terminal backend (`metrodeck-pty` or `tmux`) is available on this
/// host (or inside the target WSL distro).
pub async fn tmux_available_for(target: SessionExecutionTarget, distro: Option<&str>) -> bool {
    if target == SessionExecutionTarget::Native
        && crate::pty_backend::is_pty_preferred_for_new_native_sessions()
    {
        return true;
    }
    let mut cmd = tmux_command_for(target, distro);
    cmd.arg("-V");
    run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check whether `tmux` is installed and executable on this host.
pub async fn tmux_available() -> bool {
    tmux_available_for(SessionExecutionTarget::Native, None).await
}

/// Format a tmux **pane** target (`=<session>:`) for pane-level commands (`capture-pane`,
/// `send-keys`, `paste-buffer`). Note: session-level commands (`has-session`, `kill-session`)
/// use `=<session>` without a trailing colon, whereas pane commands require the trailing `:`.
fn exact_tmux_pane_target(session_name: &str) -> String {
    let bare = session_name.trim_start_matches('=').trim_end_matches(':');
    format!("={bare}:")
}

fn configured_tmux_sessions_cache() -> &'static std::sync::Mutex<HashSet<String>> {
    static CONFIGURED: OnceLock<std::sync::Mutex<HashSet<String>>> = OnceLock::new();
    CONFIGURED.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

fn tmux_session_created_at_cache() -> &'static std::sync::Mutex<HashMap<String, Instant>> {
    static CREATED_AT: OnceLock<std::sync::Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CREATED_AT.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn record_tmux_session_created(session_name: &str) {
    if let Ok(mut guard) = tmux_session_created_at_cache().lock() {
        guard.insert(session_name.to_string(), Instant::now());
    }
}

fn tmux_session_age(session_name: &str) -> Option<std::time::Duration> {
    tmux_session_created_at_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(session_name).map(|ts| ts.elapsed()))
}

pub(crate) fn mark_tmux_session_unconfigured(session_name: &str) {
    if let Ok(mut guard) = configured_tmux_sessions_cache().lock() {
        guard.remove(session_name);
    }
    if let Ok(mut guard) = tmux_session_created_at_cache().lock() {
        guard.remove(session_name);
    }
}

/// Apply embedded MetroDeck tmux options (`mouse on`, `status off`, `window-size latest`,
/// `aggressive-resize on`, `history-limit 2500`) to a session in a **single** batched `tmux`
/// invocation (instead of 7 sequential subprocess spawns!). Uses the `=session:` target form so
/// tmux 3.2a (Ubuntu 22.04) and newer accept it reliably, and caches already-configured live
/// sessions in memory so subsequent WebSocket attaches skip the subprocess completely.
async fn configure_tmux_session_options(
    session_name: &str,
    exec_target: SessionExecutionTarget,
    exec_distro: Option<&str>,
    force: bool,
) {
    if !force {
        if let Ok(guard) = configured_tmux_sessions_cache().lock() {
            if guard.contains(session_name) {
                return;
            }
        }
    }
    let opt_target = exact_tmux_pane_target(session_name);
    let mut batch_cmd = tmux_command_for(exec_target, exec_distro);
    batch_cmd.args([
        "set-option", "-t", opt_target.as_str(), "status", "off", ";",
        "set-option", "-t", opt_target.as_str(), "mouse", "on", ";",
        "set-option", "-t", opt_target.as_str(), "history-limit", "2500", ";",
        "set-option", "-t", opt_target.as_str(), "default-terminal", "tmux-256color", ";",
        "set-window-option", "-t", opt_target.as_str(), "pane-border-status", "off", ";",
        "set-window-option", "-t", opt_target.as_str(), "window-size", "latest", ";",
        "set-window-option", "-t", opt_target.as_str(), "aggressive-resize", "on",
    ]);
    let batched = run_tmux_output_with_timeout(&mut batch_cmd, TMUX_SETUP_TIMEOUT).await;
    if batched.as_ref().map(|o| o.status.success()).unwrap_or(false) {
        if let Ok(mut guard) = configured_tmux_sessions_cache().lock() {
            guard.insert(session_name.to_string());
        }
        return;
    }
    if batched
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
    {
        return;
    }
    // Fallback for older/unusual tmux builds where one option fails the batch
    for opt in [
        ["set-option", "-t", opt_target.as_str(), "status", "off"],
        ["set-option", "-t", opt_target.as_str(), "mouse", "on"],
        ["set-option", "-t", opt_target.as_str(), "history-limit", "2500"],
        ["set-option", "-t", opt_target.as_str(), "default-terminal", "tmux-256color"],
        ["set-window-option", "-t", opt_target.as_str(), "pane-border-status", "off"],
        ["set-window-option", "-t", opt_target.as_str(), "window-size", "latest"],
        ["set-window-option", "-t", opt_target.as_str(), "aggressive-resize", "on"],
    ] {
        let mut opt_cmd = tmux_command_for(exec_target, exec_distro);
        opt_cmd.args(opt);
        if run_tmux_output_with_timeout(&mut opt_cmd, TMUX_READ_TIMEOUT)
            .await
            .is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
        {
            return;
        }
    }
    if let Ok(mut guard) = configured_tmux_sessions_cache().lock() {
        guard.insert(session_name.to_string());
    }
}

/// Capture the current plain-text contents of a session pane (`metrodeck-pty` or legacy `tmux`).
pub async fn capture_pane_plain_for(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> Result<String, String> {
    if is_session_in_pty(session_name, target).await {
        return crate::pty_backend::PtyPool::global()
            .capture_plain(session_name)
            .await;
    }
    let pane_target = exact_tmux_pane_target(session_name);
    let mut cmd = tmux_command_for(target, distro);
    cmd.args(["capture-pane", "-p", "-J", "-S", "-300", "-t", &pane_target]);
    let out = run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
        .await
        .map_err(|e| format!("tmux capture-pane failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tmux capture-pane error: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let trimmed = raw
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(trimmed.trim_end().to_string())
}

/// Capture the current plain-text contents of a tmux pane (joined wrapped lines, trimmed).
pub async fn capture_pane_plain(session_name: &str) -> Result<String, String> {
    capture_pane_plain_for(session_name, SessionExecutionTarget::Native, None).await
}

/// Query the active foreground command name for a session pane (`metrodeck-pty` or legacy `tmux`).
pub async fn pane_current_command_for(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> Option<String> {
    if is_session_in_pty(session_name, target).await {
        let info = crate::pty_backend::PtyPool::global()
            .session_info(session_name)
            .await?;
        let raw_cmd = info
            .argv
            .iter()
            .find(|a| {
                let b = Path::new(a).file_name().and_then(|n| n.to_str()).unwrap_or(a);
                !matches!(b, "env" | "nice" | "ionice" | "systemd-run")
                    && !a.starts_with('-')
                    && !a.contains('=')
            })
            .or_else(|| info.argv.first())?;
        let base = Path::new(raw_cmd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(raw_cmd);
        return Some(base.to_string());
    }
    let pane_target = exact_tmux_pane_target(session_name);
    let mut cmd = tmux_command_for(target, distro);
    cmd.args(["display-message", "-p", "-t", &pane_target, "#{pane_current_command}"]);
    let out = run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let cmd = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if cmd.is_empty() {
        None
    } else {
        Some(cmd)
    }
}

fn tmux_send_lock(agent_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(agent_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub(crate) fn pane_looks_ready_for_input_for_runtime(pane: &str, runtime: &AgentRuntime) -> bool {
    let non_empty: Vec<&str> = pane
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    // A permission / bypass-mode choice menu (`❯ 1. Yes` / `❯ 1. No, exit`) is NOT a ready
    // chat composer — never mistake a menu cursor line for an idle input prompt!
    if pane_shows_claude_yolo_accept_dialog(pane)
        || detect_interactive_prompt_in_pane(pane).is_some()
    {
        return false;
    }
    let pane_lower = pane.to_ascii_lowercase();
    let allow_shell_prompt = matches!(runtime, AgentRuntime::Custom(_))
        || pane_lower.contains("not signed in")
        || pane_lower.contains("not found on your windows path");
    let tail_start = non_empty.len().saturating_sub(14);
    for line in &non_empty[tail_start..] {
        let lower = line.to_ascii_lowercase();
        if *line == "❯"
            || *line == ">"
            || *line == "›"
            || line.starts_with("❯ ")
            || line.starts_with("› ")
            || line.starts_with("> ")
            || lower.contains("? for shortcuts")
            || lower.contains("shift+tab to cycle")
            || lower.contains("type your message")
            || lower.contains("ask anything")
            || lower.contains("ask codex")
            || lower.contains("send a message")
            || lower.contains("use /skills")
            || lower.contains("context left")
            || lower.contains("try \"")
            || lower.contains("bypass permissions on")
            || lower.contains("accept edits on")
            || lower.contains("auto mode on")
        {
            return true;
        }
        if allow_shell_prompt
            && (line.ends_with("$ ")
                || line.ends_with('$')
                || line.ends_with("% ")
                || (line.starts_with("PS ") && line.ends_with('>')))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
fn pane_looks_ready_for_input(pane: &str) -> bool {
    pane_looks_ready_for_input_for_runtime(pane, &AgentRuntime::Custom("shell".into()))
}

/// Decide whether `send_prompt_to_tmux` must wait for the interactive TUI prompt to mount before
/// pasting keystrokes. Waiting is required not only when *this* call created the tmux session,
/// but also when a background pre-warmer (`/tmux/ensure` or `/tmux/ws`) created it seconds
/// earlier and the CLI TUI (Claude/AGY/Codex + MCP startup) is still booting up.
fn should_wait_for_tui_ready(
    created: bool,
    initial_pane: &str,
    runtime: &AgentRuntime,
) -> bool {
    if created {
        return true;
    }
    if pane_shows_claude_yolo_accept_dialog(initial_pane) {
        return true;
    }
    if pane_looks_ready_for_input_for_runtime(initial_pane, runtime) {
        return false;
    }
    if crate::engine::pane_looks_busy(initial_pane) {
        return false;
    }
    if detect_interactive_prompt_in_pane(initial_pane).is_some() {
        return false;
    }
    true
}

fn recent_creation_settle_ms(
    waited_for_ready: bool,
    ready: bool,
    session_age: Option<std::time::Duration>,
) -> u64 {
    if waited_for_ready {
        if ready { 450 } else { 800 }
    } else if session_age.is_some_and(|age| age < std::time::Duration::from_secs(4)) {
        350
    } else {
        0
    }
}

/// Isolate lines belonging to the active bottom TUI input box (ignoring historical scrollback
/// above the input box's top divider rule and status footer lines below the bottom divider).
fn extract_active_input_box_lines(pane: &str) -> Vec<&str> {
    let non_empty: Vec<&str> = pane
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }
    let tail_start = non_empty.len().saturating_sub(14);
    let tail = &non_empty[tail_start..];

    let rule_indices: Vec<usize> = tail
        .iter()
        .enumerate()
        .filter_map(|(i, l)| if is_tui_rule_line(l) { Some(i) } else { None })
        .collect();

    if rule_indices.len() >= 2 {
        let top = rule_indices[rule_indices.len() - 2];
        let bottom = rule_indices[rule_indices.len() - 1];
        if bottom > top + 1 {
            return tail[top + 1..bottom].to_vec();
        }
    }
    if let Some(&last_rule) = rule_indices.last() {
        let after_rule: Vec<&str> = tail[last_rule + 1..]
            .iter()
            .copied()
            .filter(|l| !is_tui_footer_chrome(l))
            .collect();
        if !after_rule.is_empty() {
            return after_rule;
        }
        let start = last_rule.saturating_sub(4);
        return tail[start..last_rule]
            .iter()
            .copied()
            .filter(|l| !is_tui_rule_line(l))
            .collect();
    }

    let filtered: Vec<&str> = tail
        .iter()
        .copied()
        .filter(|l| !is_tui_footer_chrome(l))
        .collect();
    let keep = filtered.len().saturating_sub(3);
    filtered[keep..].to_vec()
}

/// Whether the CLI is visibly mid-turn, which means it accepted whatever was last submitted.
///
/// Delegates to `engine::pane_looks_busy` (strict TUI chrome / spinner / footer matching) instead
/// of raw substring matching on `"thinking"` / `"working"` / `"running"` across the last 14 lines,
/// which previously false-positived whenever normal assistant prose or the user's own unsent draft
/// contained those English words — causing `classify_prompt_delivery` to skip retrying `Enter` and
/// leave the prompt sitting unsubmitted in the tmux input box.
fn pane_shows_active_turn(pane: &str) -> bool {
    crate::engine::pane_looks_busy(pane)
}

/// Exit tmux `copy-mode` on a pane if active so `capture-pane`, `send-keys`, and `Enter` always
/// target the live agent TUI instead of being swallowed by scrollback mode (which otherwise stalls
/// readiness polling for 20s and makes `send-keys -l` fail with `not in a mode` or drop prompts).
async fn exit_tmux_copy_mode_for(
    exact_target: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) {
    // `metrodeck-pty` has no copy-mode state to exit.
    if is_session_in_pty(exact_target, target).await {
        return;
    }
    let mut cmd = tmux_command_for(target, distro);
    cmd.args(["copy-mode", "-q", "-t", exact_target]);
    let _ = run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT).await;
}

/// Parsed fields from `tmux list-panes -t =<session>: -F "#{session_name}\t#{pane_dead}\t#{pane_pid}\t#{pane_current_command}\t#{pane_in_mode}"`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TmuxPaneProbe {
    is_dead: bool,
    pid: u32,
    cmd: String,
    in_mode: bool,
}

/// Whether an agent TUI appears to be drawn in this pane at all.
///
/// The distinguishing feature of every agent TUI we drive is its box: a rule line above the input
/// area and another below it. A pane that has dropped back to a bare shell has no rules, no
/// affordances, and is not busy — which is exactly the state where a paste goes into the shell
/// instead of into a conversation.
fn pane_has_agent_tui(pane: &str) -> bool {
    pane.lines().any(is_tui_rule_line)
        || pane_looks_ready_for_input_for_runtime(pane, &AgentRuntime::Claude)
        || crate::engine::pane_looks_busy(pane)
}

/// Re-probe a pane's foreground command, pid, and whether it is stuck in tmux `copy-mode`.
///
/// `ensure_tmux_session` probes this too, but its verdict can be stale by the time a prompt is
/// about to be pasted — and on the unauthenticated branch it never looks at all.
async fn probe_pane_state(
    sess_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> Option<TmuxPaneProbe> {
    if is_session_in_pty(sess_name, target).await {
        let info = crate::pty_backend::PtyPool::global()
            .session_info(sess_name)
            .await?;
        let cmd = pane_current_command_for(sess_name, target, distro)
            .await
            .unwrap_or_default();
        return Some(TmuxPaneProbe {
            is_dead: !info.alive,
            pid: info.pid.unwrap_or(0),
            cmd,
            in_mode: false,
        });
    }
    let mut cmd = tmux_command_for(target, distro);
    cmd.args([
        "list-panes",
        "-t",
        &exact_tmux_pane_target(sess_name),
        "-F",
        "#{session_name}\t#{pane_dead}\t#{pane_pid}\t#{pane_current_command}\t#{pane_in_mode}",
    ]);
    let out = run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
        .await
        .ok()
        .filter(|o| o.status.success())?;
    parse_tmux_pane_probe_with_mode(&String::from_utf8_lossy(&out.stdout), sess_name)
}

/// Whether this pane can accept an agent prompt at all.
///
/// The authoritative version of the same question `pane_has_agent_tui` answers by appearance.
/// `ensure_tmux_session` already rebuilds a session whose CLI exited to a bare shell, but only on
/// the branch where the provider's isolated env resolves — a session with no signed-in provider
/// skips that check entirely and comes back reported as "live". The prompt then goes to `bash`,
/// which *runs the user's message as a shell command* and leaves nothing behind to detect.
///
/// Checked before the paste rather than after it, because by then the damage is done.
pub(crate) fn pane_can_accept_agent_prompt(
    runtime: &AgentRuntime,
    pane_cmd: &str,
    has_agent_descendant: bool,
) -> bool {
    // A `Custom` session is a shell on purpose; its pane command is supposed to be a shell.
    if matches!(runtime, AgentRuntime::Custom(_)) {
        return true;
    }
    if !crate::recovery::is_bare_shell_command(pane_cmd) {
        return true;
    }
    // A shell is the pane's foreground command while the agent runs as its child, so a live
    // descendant means the CLI is there and simply not in the foreground.
    has_agent_descendant
}

/// Prefix on `send_prompt_to_tmux` errors when an interactive CLI (notably AGY) cannot accept a
/// prompt yet because its executor is still finishing the previous input. Callers use this to
/// wait for the executor to settle and retry (or re-queue at the front) instead of dropping the
/// prompt or flipping the session into a false `NeedsInput` failure.
pub(crate) const TMUX_EXECUTOR_BUSY_PREFIX: &str = "tmux_executor_busy:";

pub(crate) fn is_tmux_executor_busy_error(err: &str) -> bool {
    err.starts_with(TMUX_EXECUTOR_BUSY_PREFIX)
}

/// Prefix on `send_prompt_to_tmux` errors when a freshly spawned or cold-resumed agent CLI
/// (e.g. AGY hydrating a large multi-thousand-step conversation or Claude/Codex initializing MCPs)
/// is still alive and booting up — or blocked on an interactive startup dialog — so callers MUST
/// wait for its TUI to mount instead of blasting keystrokes into cooked-mode PTY stdout.
pub(crate) const TMUX_CLI_STARTING_PREFIX: &str = "tmux_cli_starting:";

pub(crate) fn is_tmux_cli_starting_error(err: &str) -> bool {
    err.starts_with(TMUX_CLI_STARTING_PREFIX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnreadyTuiAction {
    Proceed,
    StillStarting,
    BlockedByInteractivePrompt,
    CliNotRunning,
}

/// Decide what `send_prompt_to_tmux` must do when the initial readiness wait finishes without
/// seeing an interactive input prompt. Never paste into a still-booting cooked-mode PTY or into
/// an active modal permission dialog.
pub(crate) fn classify_unready_tui_after_wait(
    pane: &str,
    runtime: &AgentRuntime,
    cli_alive: bool,
) -> UnreadyTuiAction {
    if pane_looks_ready_for_input_for_runtime(pane, runtime) {
        return UnreadyTuiAction::Proceed;
    }
    if detect_interactive_prompt_in_pane(pane).is_some()
        || pane_shows_claude_yolo_accept_dialog(pane)
    {
        return UnreadyTuiAction::BlockedByInteractivePrompt;
    }
    if !matches!(runtime, AgentRuntime::Agy) && crate::engine::pane_looks_busy(pane) {
        return UnreadyTuiAction::Proceed;
    }
    if cli_alive {
        UnreadyTuiAction::StillStarting
    } else {
        UnreadyTuiAction::CliNotRunning
    }
}

/// Check whether the underlying agent CLI process is still alive inside `sess_name` (as opposed
/// to exited or dropped back to a bare shell).
pub(crate) async fn is_session_cli_still_alive(
    sess_name: &str,
    runtime: &AgentRuntime,
    exec_target: SessionExecutionTarget,
    exec_distro: Option<&str>,
) -> bool {
    let Some(probe) = probe_pane_state(sess_name, exec_target, exec_distro).await else {
        return false;
    };
    if probe.is_dead {
        return false;
    }
    let local_pane = !crate::interop::is_cross_to_windows(exec_target)
        && !crate::interop::is_cross_to_wsl(exec_target);
    if !local_pane {
        return true;
    }
    let has_descendant = crate::recovery::has_live_agent_descendant(probe.pid, runtime);
    pane_can_accept_agent_prompt(runtime, &probe.cmd, has_descendant)
}

/// Normalize pane text for error-string scanning so narrow-pane line wraps and box-drawing borders
/// (e.g. `│ Failed to send message: executor has not\n│ processed the previous input yet`) still
/// match reliably.
fn normalize_pane_for_error_scan(pane: &str) -> String {
    let mut out = String::with_capacity(pane.len());
    let mut prev_space = true;
    for ch in pane.chars() {
        if matches!(
            ch,
            '│' | '┃' | '─' | '━' | '═' | '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘'
        ) || ch.is_whitespace()
        {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    out
}

/// Count occurrences of AGY's executor-busy rejection notice in a pane snapshot.
pub(crate) fn count_executor_busy_rejections(pane: &str) -> usize {
    let norm = normalize_pane_for_error_scan(pane);
    if norm.is_empty() {
        return 0;
    }
    // Canonicalize the full error first so a single AGY line containing both
    // `failed to send message: executor` and `executor has not processed the previous input yet`
    // is counted once rather than twice.
    const MARKER: &str = "\u{1e}";
    let collapsed = norm
        .replace(
            "failed to send message: executor has not processed the previous input yet",
            MARKER,
        )
        .replace("executor has not processed the previous input yet", MARKER)
        .replace("failed to send message: executor", MARKER)
        .replace("previous input has not been processed", MARKER);
    collapsed.matches(MARKER).count()
}

fn pane_tail_lines(pane: &str, max_lines: usize) -> String {
    let non_empty: Vec<&str> = pane
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = non_empty.len().saturating_sub(max_lines);
    non_empty[start..].join("\n")
}

/// True when `after` contains a newly printed AGY executor-busy rejection compared to `before`.
///
/// Comparing both the full pane count AND the bottom 14-line tail catches both standard appends
/// and scroll-off cases where an old rejection scrolled off the top while a new one printed at
/// the bottom, while never false-triggering on an unchanged historical error in scrollback.
pub(crate) fn pane_shows_new_executor_busy_rejection(before: &str, after: &str) -> bool {
    if count_executor_busy_rejections(after) > count_executor_busy_rejections(before) {
        return true;
    }
    let before_tail = pane_tail_lines(before, 14);
    let after_tail = pane_tail_lines(after, 14);
    count_executor_busy_rejections(&after_tail) > count_executor_busy_rejections(&before_tail)
}

/// What became of a prompt after it was pasted and Enter was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptDelivery {
    /// The CLI took it: visibly mid-turn, or the draft left the input box.
    Submitted,
    /// Pasted but still sitting unsubmitted. Press Enter again.
    DraftUnsent,
    /// The CLI rejected the submission because its executor has not finished the previous input.
    RejectedBusy,
    /// Nothing took it. Must never be reported as sent.
    NeverArrived,
}

/// Classify what happened to a prompt after Enter.
///
/// The check this replaces asked one question — "is the draft still in the input box?" — and
/// answered `false` in two opposite situations: when the CLI had submitted the prompt, and when
/// the pane had never received it at all. Both reported success.
///
/// The second case is not hypothetical. An agent CLI that exits leaves its tmux session alive at a
/// bare shell; on this host 95 of 108 live panes were sitting at one. A shell consumes the pasted
/// text and the trailing newline and prints a fresh prompt, so the resulting tail looks exactly
/// like a clean submit — no draft, no error. The prompt was executed as a shell command and the
/// daemon reported it delivered, which is how a message could show as sent and never appear in the
/// conversation.
///
/// `agent_tui_expected` is false for `Custom` shell sessions, where a shell *is* the destination.
pub(crate) fn classify_prompt_delivery(
    pane: &str,
    prompt: &str,
    agent_tui_expected: bool,
) -> PromptDelivery {
    // Mid-turn is the strongest possible evidence of acceptance, and it outranks everything else:
    // a long prompt can still be echoed in scrollback while the agent works on it.
    //
    // Currently redundant — `pane_still_has_unsent_draft` short-circuits on the same signals, and
    // `pane_has_agent_tui` folds in `pane_looks_busy` — so no test can distinguish removing it.
    // Kept deliberately: it states the precedence that the two checks below depend on, and if
    // either of them stops recognising an active turn this is what keeps a working agent from
    // being reported as a delivery failure.
    if pane_shows_active_turn(pane) {
        return PromptDelivery::Submitted;
    }
    // Before the draft check, not after it. With no agent TUI on screen there is no input box for
    // a draft to sit in, so a "draft" match is really the shell echoing back the command it just
    // ran — and treating that as unsent makes the retry loop press Enter into bash a second time,
    // running the prompt again, before still reporting success.
    if agent_tui_expected && !pane_has_agent_tui(pane) {
        return PromptDelivery::NeverArrived;
    }
    if pane_still_has_unsent_draft(pane, prompt) {
        return PromptDelivery::DraftUnsent;
    }
    // An agent TUI is present and holds no draft, so it took the prompt. Staying conservative
    // here matters: reporting a delivered prompt as lost would strand it in the queue and invite a
    // duplicate send, which is the opposite failure and just as bad.
    PromptDelivery::Submitted
}

/// True when `line` starts with an input-box prompt sigil (`❯`, `›`, or optionally `>`)
/// after optional box-drawing border (`│`) and leading whitespace.
fn line_has_input_box_prompt_sigil(line: &str, include_ascii_gt: bool) -> bool {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('│') {
        s = rest.trim_start();
    }
    if let Some(rest) = s.strip_suffix('│') {
        s = rest.trim_end();
    }
    let sigils: &[&str] = if include_ascii_gt {
        &["❯", "›", ">"]
    } else {
        &["❯", "›"]
    };
    for sigil in sigils {
        if let Some(rest) = s.strip_prefix(sigil) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                return true;
            }
        }
    }
    false
}

/// True when the bottom of the pane contains a bordered TUI input box enclosed between two
/// horizontal divider rules (`────` above and below the active prompt).
fn pane_has_bordered_input_box(pane: &str) -> bool {
    let non_empty: Vec<&str> = pane
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    let tail_start = non_empty.len().saturating_sub(14);
    let tail = &non_empty[tail_start..];
    let rule_indices: Vec<usize> = tail
        .iter()
        .enumerate()
        .filter_map(|(i, l)| if is_tui_rule_line(l) { Some(i) } else { None })
        .collect();
    if rule_indices.len() >= 2 {
        let top = rule_indices[rule_indices.len() - 2];
        let bottom = rule_indices[rule_indices.len() - 1];
        return bottom > top + 1;
    }
    false
}

/// Strip leading box-drawing borders and prompt sigils (`❯`, `>`, `›`) from an input-box line.
fn strip_input_box_prompt_prefix(line: &str) -> &str {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('│') {
        s = rest.trim_start();
    }
    if let Some(rest) = s.strip_suffix('│') {
        s = rest.trim_end();
    }
    for sigil in ["❯", "›", ">"] {
        if let Some(rest) = s.strip_prefix(sigil) {
            // Only strip the sigil if followed by whitespace or end-of-line so `>>` or `>foo` isn't misread.
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                s = rest.trim_start();
                break;
            }
        }
    }
    s.trim()
}

/// True when `content` (already stripped of `❯`/`>`/`›`) is a known dim TUI placeholder hint
/// rather than real user-typed or Escape-restored draft text.
fn is_tui_input_placeholder_line(content: &str) -> bool {
    if content.is_empty() {
        return true;
    }
    let lower = content.to_ascii_lowercase();
    lower.starts_with("try \"")
        || lower.starts_with("try '")
        || lower.starts_with("try “")
        || lower.starts_with("ask anything")
        || lower.starts_with("ask claude")
        || lower.starts_with("message claude")
        || lower.starts_with("type your message")
        || lower.starts_with("type a message")
        || lower.starts_with("send a message")
        || lower.starts_with("enter a prompt")
        || lower.starts_with("what would you like")
        || lower.starts_with("/help")
        || lower.starts_with("? for shortcuts")
        || lower.starts_with("press enter")
        || lower.starts_with("press tab")
        || is_tui_footer_chrome(content)
}

/// Extract non-empty, non-placeholder draft lines currently sitting inside the active TUI input box.
///
/// Anchors on an explicit prompt-sigil line (`❯`/`›`/`>`) so normal assistant output or spinners
/// above the input box are never misclassified as user draft text, and ignores interactive
/// permission dialogs (`❯ 1. Yes`).
pub(crate) fn extract_non_empty_input_box_draft_lines(pane: &str) -> Vec<String> {
    if !pane_has_agent_tui(pane) || detect_interactive_prompt_in_pane(pane).is_some() {
        return Vec::new();
    }
    if pane_shows_active_turn(pane) && !pane_has_bordered_input_box(pane) {
        return Vec::new();
    }
    let box_lines = extract_active_input_box_lines(pane);
    let Some(prompt_start) = box_lines
        .iter()
        .rposition(|l| line_has_input_box_prompt_sigil(l, false))
        .or_else(|| {
            box_lines
                .iter()
                .rposition(|l| line_has_input_box_prompt_sigil(l, true))
        })
    else {
        return Vec::new();
    };
    box_lines[prompt_start..]
        .iter()
        .copied()
        .map(strip_input_box_prompt_prefix)
        .filter(|c| !is_tui_input_placeholder_line(c))
        .map(str::to_string)
        .collect()
}

/// True when the extracted input-box draft contains an opaque collapsed paste/image token whose
/// underlying contents cannot be verified against a specific target prompt.
fn draft_lines_contain_opaque_paste_token(draft_lines: &[String]) -> bool {
    draft_lines.iter().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.contains("[pasted text #")
            || lower.contains("[pasted content")
            || lower.contains("[image #")
    })
}

/// True when the literal text sitting in the TUI input box already matches `target_prompt`
/// (e.g. from a `DraftUnsent` retry), so we should press Enter without pasting a second copy.
///
/// Returns `false` for opaque `[Pasted text #...]` / `[Image #...]` tokens because we cannot tell
/// whether an opaque token belongs to an interrupted Prompt 1 or to `target_prompt`; treating
/// opaque tokens as `StaleOtherDraft` clears them and pastes `target_prompt` cleanly.
fn draft_matches_target_prompt(draft_lines: &[String], target_prompt: &str) -> bool {
    if draft_lines.is_empty() || draft_lines_contain_opaque_paste_token(draft_lines) {
        return false;
    }
    let target_norm = target_prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if target_norm.is_empty() {
        return false;
    }
    let draft_norm = draft_lines
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if draft_norm == target_norm {
        return true;
    }
    if target_norm.len() > 64 && draft_norm.len() <= target_norm.len() + 24 {
        let first_needle: String = target_prompt
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(36)
            .collect();
        let last_needle: String = target_prompt
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(36)
            .collect();
        if !first_needle.is_empty()
            && !last_needle.is_empty()
            && draft_norm.starts_with(&first_needle)
            && draft_norm.contains(&last_needle)
        {
            return true;
        }
    }
    false
}

/// State of the active TUI input box immediately before pasting a new prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrePasteInputState {
    /// Input box is empty (or only shows a dim placeholder), or no agent TUI is expected.
    Clean,
    /// This exact prompt is already sitting in the input box (e.g. from a `DraftUnsent` retry):
    /// skip pasting and press Enter only so the prompt is never duplicated (`<p><p>`).
    TargetPromptAlreadyDrafted,
    /// A different stale or Escape-restored draft (e.g. Prompt 1 restored when Claude Code was
    /// interrupted by Force Send) is sitting in the input box: clear it before pasting Prompt 2
    /// so the two prompts never concatenate (`<p1><p2>`).
    StaleOtherDraft,
}

/// Classify what (if anything) is already sitting in the TUI input box right before pasting.
pub(crate) fn classify_pre_paste_input_box(
    pane: &str,
    target_prompt: &str,
    agent_tui_expected: bool,
) -> PrePasteInputState {
    if !agent_tui_expected
        || !pane_has_agent_tui(pane)
        || detect_interactive_prompt_in_pane(pane).is_some()
    {
        return PrePasteInputState::Clean;
    }
    let draft_lines = extract_non_empty_input_box_draft_lines(pane);
    if draft_lines.is_empty() {
        return PrePasteInputState::Clean;
    }
    if !pane_shows_active_turn(pane) && draft_matches_target_prompt(&draft_lines, target_prompt) {
        return PrePasteInputState::TargetPromptAlreadyDrafted;
    }
    PrePasteInputState::StaleOtherDraft
}

/// True when the remaining input-box draft clearly contains multi-line content or pasted-block
/// tokens (`[Pasted text #`, `[Image #`) where a single `Ctrl+U` cannot clear the whole buffer.
fn draft_needs_multiline_clear(draft_lines: &[String]) -> bool {
    draft_lines.len() >= 2 || draft_lines_contain_opaque_paste_token(draft_lines)
}

/// Safely clear any non-empty draft sitting in a Claude/AGY TUI input box so a force-sent or
/// retried prompt never appends onto a previously restored prompt (`<p1><p2>`).
///
/// Uses `C-e` + `C-u` first (a harmless no-op if the prompt happens to be empty or only holds a
/// dim ghost suggestion). Only if confirmed multi-line/pasted draft text STILL remains on an idle
/// Claude Code prompt does it send a single `C-c` (which clears a non-empty multi-line draft in
/// Claude Code without exiting; never sent on an empty prompt or while a turn is active).
async fn clear_non_empty_tui_draft_for(
    exact_target: &str,
    runtime: &AgentRuntime,
    exec_target: SessionExecutionTarget,
    exec_distro: Option<&str>,
) {
    if !matches!(runtime, AgentRuntime::Claude | AgentRuntime::Agy) {
        return;
    }
    let in_pty = is_session_in_pty(exact_target, exec_target).await;
    // 1. Move to end of line and kill to start of line (`C-e`, `C-u`). Harmless on empty prompt.
    if in_pty {
        let _ = crate::pty_backend::PtyPool::global()
            .send_raw(exact_target, b"\x05\x15")
            .await;
    } else {
        let mut clear_cmd = tmux_command_for(exec_target, exec_distro);
        clear_cmd.args(["send-keys", "-t", exact_target, "C-e", "C-u"]);
        let _ = run_tmux_output_with_timeout(&mut clear_cmd, TMUX_READ_TIMEOUT).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(110)).await;

    let Ok(after_cu) = capture_pane_plain_for(exact_target, exec_target, exec_distro).await else {
        return;
    };
    let mut remaining = extract_non_empty_input_box_draft_lines(&after_cu);
    if remaining.is_empty() {
        return;
    }

    if matches!(runtime, AgentRuntime::Claude)
        && !pane_shows_active_turn(&after_cu)
        && draft_needs_multiline_clear(&remaining)
    {
        // Claude Code clears a non-empty multi-line/pasted draft on a single Ctrl+C (it only
        // prompts/exits on repeated Ctrl+C when the input box is already empty).
        if in_pty {
            let _ = crate::pty_backend::PtyPool::global()
                .send_raw(exact_target, b"\x03")
                .await;
        } else {
            let mut cc_cmd = tmux_command_for(exec_target, exec_distro);
            cc_cmd.args(["send-keys", "-t", exact_target, "C-c"]);
            let _ = run_tmux_output_with_timeout(&mut cc_cmd, TMUX_READ_TIMEOUT).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        return;
    }

    // For AGY (or remaining multi-line lines), step back across lines with `C-e`, `C-u`, `BSpace`
    // while the draft shrinks, bounded to at most 4 iterations so we never hang.
    for _ in 0..4 {
        let prev_len = remaining.iter().map(|s| s.len()).sum::<usize>();
        if in_pty {
            let _ = crate::pty_backend::PtyPool::global()
                .send_raw(exact_target, b"\x05\x15\x7f")
                .await;
        } else {
            let mut step_cmd = tmux_command_for(exec_target, exec_distro);
            step_cmd.args(["send-keys", "-t", exact_target, "C-e", "C-u", "BSpace"]);
            let _ = run_tmux_output_with_timeout(&mut step_cmd, TMUX_READ_TIMEOUT).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(90)).await;
        let Ok(fresh) = capture_pane_plain_for(exact_target, exec_target, exec_distro).await else {
            break;
        };
        remaining = extract_non_empty_input_box_draft_lines(&fresh);
        let next_len = remaining.iter().map(|s| s.len()).sum::<usize>();
        if remaining.is_empty() || next_len >= prev_len {
            break;
        }
    }
}

/// Detect when a freshly pasted prompt is still sitting unsubmitted in the TUI input box
/// (e.g. Claude Code's `[Pasted text #1 +22 lines]` or prompt text still after `❯`/`›`/`>`).
fn pane_still_has_unsent_draft(pane: &str, prompt: &str) -> bool {
    let non_empty: Vec<&str> = pane
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    // If the CLI already transitioned into an active working/thinking state, it was submitted!
    if pane_shows_active_turn(pane) {
        return false;
    }

    let input_box = extract_active_input_box_lines(pane);
    if input_box.is_empty() {
        return false;
    }
    if input_box
        .iter()
        .all(|l| matches!(l.trim(), "❯" | ">" | "›" | "│ ❯" | "│ >" | "│ ›"))
    {
        return false;
    }

    let first_line_needle: String = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(36)
        .collect();
    let last_line_needle: String = prompt
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(36)
        .collect();

    for line in &input_box {
        let lower = line.to_ascii_lowercase();
        if lower.contains("[pasted text #")
            || lower.contains("[pasted content")
            || lower.contains("[image #")
        {
            return true;
        }
        if !first_line_needle.is_empty() && line.contains(&first_line_needle) {
            return true;
        }
        if !last_line_needle.is_empty() && line.contains(&last_line_needle) {
            return true;
        }
    }
    false
}

/// Normalize pasted prompt text so newlines stay pure LF (`\n`) and embedded escape sequences
/// cannot prematurely close bracketed paste (`\x1b[201~`) or inject stray CR (`\r`) submits.
fn sanitize_paste_payload(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace("\x1b[200~", "")
        .replace("\x1b[201~", "")
}

/// Compute initial post-paste settle wait scaled gently by payload size so large mega prompts
/// finish draining across 4 KiB kernel PTY chunks before Enter is pressed.
fn paste_initial_settle_ms(payload_bytes: usize) -> u64 {
    let extra = ((payload_bytes / 2048) as u64).saturating_mul(50).min(1000);
    350 + extra
}

/// Wait until a bracketed paste has finished streaming into the tmux pane and the TUI stops
/// re-rendering paste chunks (2 consecutive identical captures, bounded so we never stall).
async fn wait_for_paste_to_settle(
    exact_target: &str,
    payload_bytes: usize,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) {
    let initial_ms = paste_initial_settle_ms(payload_bytes);
    tokio::time::sleep(std::time::Duration::from_millis(initial_ms)).await;

    if payload_bytes <= 1024 {
        return;
    }

    let mut prev = capture_pane_plain_for(exact_target, target, distro)
        .await
        .unwrap_or_default();
    let mut stable_ticks = 0u8;
    for _ in 0..10 {
        tokio::time::sleep(std::time::Duration::from_millis(160)).await;
        let Ok(curr) = capture_pane_plain_for(exact_target, target, distro).await else {
            break;
        };
        if curr == prev {
            stable_ticks += 1;
            if stable_ticks >= 2 {
                break;
            }
        } else {
            stable_ticks = 0;
            prev = curr;
        }
    }
}

/// Deliver text into a tmux pane using bracketed paste (`load-buffer` + `paste-buffer -p -r`)
/// for multiline/long prompts (or when `force_bracketed` is true, e.g. image file paths for
/// AGY's `handleImplicitPasteMedia` and Claude Code's `[Image #1]` paste detector).
///
/// Passing `-r` is critical: without `-r`, tmux replaces every `\n` with `\r` (Enter), which
/// breaks mega prompts across 4 KiB PTY chunk boundaries into multiple separate submissions.
async fn deliver_text_to_tmux_opts_for(
    exact_target: &str,
    text: &str,
    force_bracketed: bool,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> Result<bool, String> {
    let use_bracketed_paste =
        force_bracketed || text.contains('\n') || text.contains('\r') || text.len() > 160;
    if is_session_in_pty(exact_target, target).await {
        let payload = if use_bracketed_paste {
            sanitize_paste_payload(text)
        } else {
            text.to_string()
        };
        crate::pty_backend::PtyPool::global()
            .send_input(exact_target, payload.as_bytes(), use_bracketed_paste, false)
            .await?;
        return Ok(use_bracketed_paste);
    }
    if use_bracketed_paste {
        let sanitized = sanitize_paste_payload(text);
        let mut last_err = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            }
            let buf_name = format!("ae_paste_{}", uuid::Uuid::new_v4().simple());
            let mut load_cmd = tmux_command_for(target, distro);
            load_cmd
                .args(["load-buffer", "-b", &buf_name, "-"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            let mut load = load_cmd
                .spawn()
                .map_err(|e| format!("tmux load-buffer spawn failed: {e}"))?;

            if let Some(mut stdin) = load.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = tokio::time::timeout(
                    TMUX_SETUP_TIMEOUT,
                    async {
                        let _ = stdin.write_all(sanitized.as_bytes()).await;
                        let _ = stdin.shutdown().await;
                    },
                )
                .await;
            }

            let load_out = tokio::time::timeout(TMUX_SETUP_TIMEOUT, load.wait_with_output())
                .await
                .map_err(|_| "tmux load-buffer timed out".to_string())?
                .map_err(|e| format!("tmux load-buffer wait failed: {e}"))?;

            if load_out.status.success() {
                let mut paste_cmd = tmux_command_for(target, distro);
                paste_cmd.args([
                    "paste-buffer",
                    "-p",
                    "-r",
                    "-d",
                    "-b",
                    &buf_name,
                    "-t",
                    exact_target,
                ]);
                let paste_out = run_tmux_output_with_timeout(&mut paste_cmd, TMUX_SETUP_TIMEOUT)
                    .await
                    .map_err(|e| format!("tmux paste-buffer failed: {e}"))?;
                if paste_out.status.success() {
                    return Ok(true);
                }
                last_err = format!(
                    "tmux paste-buffer error: {}",
                    String::from_utf8_lossy(&paste_out.stderr).trim()
                );
                let mut del_cmd = tmux_command_for(target, distro);
                del_cmd.args(["delete-buffer", "-b", &buf_name]);
                let _ = run_tmux_output_with_timeout(&mut del_cmd, TMUX_READ_TIMEOUT).await;
            } else {
                last_err = format!(
                    "tmux load-buffer error: {}",
                    String::from_utf8_lossy(&load_out.stderr).trim()
                );
            }
        }
        if sanitized.contains('\n') || sanitized.len() > 160 {
            return Err(if last_err.is_empty() {
                "tmux bracketed paste failed for multiline/large prompt".into()
            } else {
                last_err
            });
        }
    }

    let mut send_cmd = tmux_command_for(target, distro);
    send_cmd.args(["send-keys", "-t", exact_target, "-l", "--", text]);
    let mut send_text = run_tmux_output_with_timeout(&mut send_cmd, TMUX_READ_TIMEOUT)
        .await
        .map_err(|e| format!("tmux send-keys failed: {e}"))?;
    if !send_text.status.success() {
        let stderr = String::from_utf8_lossy(&send_text.stderr);
        // Defensive recovery if a concurrent tmux client scrolled into copy-mode right before send.
        if stderr.to_ascii_lowercase().contains("not in a mode") {
            exit_tmux_copy_mode_for(exact_target, target, distro).await;
            let mut retry_cmd = tmux_command_for(target, distro);
            retry_cmd.args(["send-keys", "-t", exact_target, "-l", "--", text]);
            send_text = run_tmux_output_with_timeout(&mut retry_cmd, TMUX_READ_TIMEOUT)
                .await
                .map_err(|e| format!("tmux send-keys retry failed: {e}"))?;
        }
    }
    if !send_text.status.success() {
        return Err(format!(
            "tmux send-keys error: {}",
            String::from_utf8_lossy(&send_text.stderr).trim()
        ));
    }
    Ok(use_bracketed_paste)
}

async fn deliver_text_to_tmux_for(
    exact_target: &str,
    text: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> Result<bool, String> {
    deliver_text_to_tmux_opts_for(exact_target, text, false, target, distro).await
}

/// Extract `[Attached image: /abs/path.png]` lines from a prompt so AGY & Claude Code can each
/// ingest pasted images using their native TUI paste handlers while preserving clean caption text.
fn split_attached_images(prompt: &str) -> (Vec<String>, String) {
    let mut images = Vec::new();
    let mut lines = Vec::new();
    for line in prompt.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("[Attached image:")
            .and_then(|s| s.strip_suffix(']'))
        {
            let path = rest.trim();
            if !path.is_empty() && Path::new(path).is_file() {
                images.push(path.to_string());
                continue;
            }
        }
        lines.push(line);
    }
    (images, lines.join("\n").trim().to_string())
}

async fn send_enter_key_for(
    exact_target: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> Result<(), String> {
    if is_session_in_pty(exact_target, target).await {
        crate::pty_backend::PtyPool::global()
            .send_raw(exact_target, b"\r")
            .await?;
        return Ok(());
    }
    let mut cmd = tmux_command_for(target, distro);
    cmd.args(["send-keys", "-t", exact_target, "Enter"]);
    let send_enter = run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
        .await
        .map_err(|e| format!("tmux Enter failed: {e}"))?;
    if !send_enter.status.success() {
        return Err(format!(
            "tmux Enter error: {}",
            String::from_utf8_lossy(&send_enter.stderr).trim()
        ));
    }
    Ok(())
}

fn pane_shows_claude_yolo_accept_dialog(pane: &str) -> bool {
    let lower = pane.to_ascii_lowercase();
    (lower.contains("bypass permissions mode") || lower.contains("dangerously-skip-permissions"))
        && (lower.contains("yes, i accept") || lower.contains("no, exit"))
}

fn claim_yolo_accept_send(session_name: &str) -> bool {
    static SENT: OnceLock<std::sync::Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let map = SENT.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(prev) = guard.get(session_name) {
        if now.duration_since(*prev) < std::time::Duration::from_secs(5) {
            return false;
        }
    }
    guard.insert(session_name.to_string(), now);
    true
}

pub(crate) async fn maybe_accept_claude_yolo_dialog(
    session_name: &str,
    exact_target: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
    pane: &str,
) -> bool {
    if !pane_shows_claude_yolo_accept_dialog(pane) {
        return false;
    }
    if !claim_yolo_accept_send(session_name) {
        return false;
    }
    if is_session_in_pty(exact_target, target).await {
        let _ = crate::pty_backend::PtyPool::global()
            .send_key(exact_target, "Down")
            .await;
    } else {
        let mut down_cmd = tmux_command_for(target, distro);
        down_cmd.args(["send-keys", "-t", exact_target, "Down"]);
        let _ = run_tmux_output_with_timeout(&mut down_cmd, TMUX_READ_TIMEOUT).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let _ = send_enter_key_for(exact_target, target, distro).await;
    true
}

/// Ensure the agent's unified tmux session is running, wait for the interactive TUI prompt
/// to mount if newly created, deliver `prompt` cleanly (bracketed paste for multiline), and
/// press `Enter` (with automatic verification retry so pasted prompts never sit unsent).
/// Serialized per-agent so rapid queued prompts never interleave text and `Enter` keystrokes.
/// Stand-in caption for an image sent to AGY with nothing written alongside it.
///
/// A statement rather than an instruction: the reader attached an image and said nothing, so
/// inventing "describe this" would put words in their mouth and steer a reply they did not ask
/// for. This says only what is true, and leaves the agent to read the image in the context of
/// whatever came before.
pub(crate) const AGY_IMAGE_ONLY_CAPTION: &str = "Image attached.";

/// The caption actually sent alongside an image.
///
/// AGY will not submit a message that is only an image — the paste lands, Enter does nothing, and
/// the prompt sits in the composer looking sent. Claude and Codex accept one on its own, so they
/// are left exactly as they were rather than having a caption invented for them.
pub(crate) fn effective_image_caption(runtime: &AgentRuntime, caption: &str) -> String {
    if !caption.trim().is_empty() {
        return caption.to_string();
    }
    if matches!(runtime, AgentRuntime::Agy) {
        return AGY_IMAGE_ONLY_CAPTION.to_string();
    }
    String::new()
}

pub async fn send_prompt_to_tmux(
    state: &AppState,
    agent_id: &str,
    prompt: &str,
) -> Result<(String, String, bool), String> {
    let lock = tmux_send_lock(agent_id);
    let _guard = lock.lock().await;

    let spec = state.store.get_agent_session(agent_id).ok();
    let exec_target = spec
        .as_ref()
        .map(|s| s.execution_target)
        .unwrap_or(SessionExecutionTarget::Native);
    let exec_distro = spec.as_ref().and_then(|s| s.execution_distro.clone());
    let runtime = spec
        .as_ref()
        .map(|s| s.runtime.clone())
        .unwrap_or(AgentRuntime::Custom("shell".into()));
    let yolo_enabled = spec
        .as_ref()
        .map(|s| s.yolo || s.permission_mode.as_deref() == Some("yolo"))
        .unwrap_or(false)
        || state
            .store
            .get_entity(agent_id)
            .ok()
            .and_then(|e| e.attributes.get("yolo").and_then(|v| v.as_bool()))
            .unwrap_or(false);

    let (session_name, created) = ensure_tmux_session(state, agent_id).await?;
    let exact_target = exact_tmux_pane_target(&session_name);
    let session_age = tmux_session_age(&session_name);

    // Refuse to type a prompt into a shell, and cancel tmux copy-mode if a user left the pane
    // scrolled up in the Tmux tab (otherwise capture-pane reads stale scrollback for 20s and
    // send-keys / Enter get swallowed by copy-mode or fail with `not in a mode`).
    // `has_live_agent_descendant` reads the local `/proc`, so it can only speak for local panes.
    let local_pane = !crate::interop::is_cross_to_windows(exec_target)
        && !crate::interop::is_cross_to_wsl(exec_target);
    if !created {
        if let Some(probe) =
            probe_pane_state(&session_name, exec_target, exec_distro.as_deref()).await
        {
            if local_pane {
                let has_descendant =
                    crate::recovery::has_live_agent_descendant(probe.pid, &runtime);
                if !pane_can_accept_agent_prompt(&runtime, &probe.cmd, has_descendant) {
                    tracing::warn!(
                        agent_id = %agent_id,
                        tmux_session = %session_name,
                        pane_cmd = %probe.cmd,
                        "refusing to paste a prompt into a bare shell; agent CLI is not running"
                    );
                    return Err(format!(
                        "prompt was not delivered: the agent CLI is not running in tmux session `{session_name}` (pane is at `{}`)",
                        probe.cmd
                    ));
                }
            }
            if probe.in_mode {
                tracing::info!(
                    agent_id = %agent_id,
                    tmux_session = %session_name,
                    "exiting tmux copy-mode before prompt delivery"
                );
                exit_tmux_copy_mode_for(&exact_target, exec_target, exec_distro.as_deref()).await;
            }
        }
    }

    let initial_pane = if created {
        String::new()
    } else {
        capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref())
            .await
            .unwrap_or_default()
    };

    let waited_for_ready = should_wait_for_tui_ready(created, &initial_pane, &runtime);
    let mut ready = !waited_for_ready;
    if waited_for_ready {
        // Wait for freshly launched Claude Code / AGY / Codex TUI (including MCP startup)
        // to print its interactive prompt before pasting anything — even when a background
        // `/tmux/ensure` pre-warm created the tmux session moments before this prompt arrived.
        if !initial_pane.is_empty()
            && yolo_enabled
            && matches!(runtime, AgentRuntime::Claude)
        {
            let _ = maybe_accept_claude_yolo_dialog(
                &session_name,
                &exact_target,
                exec_target,
                exec_distro.as_deref(),
                &initial_pane,
            )
            .await;
        }
        for _ in 0..80 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            if let Ok(pane) =
                capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref()).await
            {
                if yolo_enabled
                    && matches!(runtime, AgentRuntime::Claude)
                    && maybe_accept_claude_yolo_dialog(
                        &session_name,
                        &exact_target,
                        exec_target,
                        exec_distro.as_deref(),
                        &pane,
                    )
                    .await
                {
                    continue;
                }
                if pane_looks_ready_for_input_for_runtime(&pane, &runtime) {
                    ready = true;
                    break;
                }
                if !created
                    && !matches!(runtime, AgentRuntime::Agy)
                    && crate::engine::pane_looks_busy(&pane)
                {
                    ready = true;
                    break;
                }
            }
        }
    }

    // Never blast keystrokes into a still-booting cooked-mode PTY or a blocking modal dialog!
    // If a cold-resumed CLI (e.g. AGY hydrating a large conversation under disk contention) is
    // still alive after the initial 20s wait, defer cleanly via `TMUX_CLI_STARTING_PREFIX` so the
    // engine waits for the TUI to finish mounting and delivers the prompt intact without raw echo
    // garbage or dropped follow-ups.
    if waited_for_ready && !ready && !matches!(runtime, AgentRuntime::Custom(_)) {
        let latest_pane =
            capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref())
                .await
                .unwrap_or_default();
        let cli_alive =
            is_session_cli_still_alive(&session_name, &runtime, exec_target, exec_distro.as_deref())
                .await;
        match classify_unready_tui_after_wait(&latest_pane, &runtime, cli_alive) {
            UnreadyTuiAction::Proceed => {
                ready = true;
            }
            UnreadyTuiAction::BlockedByInteractivePrompt => {
                tracing::info!(
                    agent_id = %agent_id,
                    tmux_session = %session_name,
                    "deferring prompt delivery because an interactive startup/permission dialog is active"
                );
                return Err(format!(
                    "{TMUX_CLI_STARTING_PREFIX} interactive dialog is blocking tmux session `{session_name}`"
                ));
            }
            UnreadyTuiAction::StillStarting => {
                tracing::info!(
                    agent_id = %agent_id,
                    tmux_session = %session_name,
                    runtime = %runtime.default_command(),
                    "agent CLI is still alive and booting up after initial readiness wait; deferring prompt delivery without pasting"
                );
                return Err(format!(
                    "{TMUX_CLI_STARTING_PREFIX} agent CLI in tmux session `{session_name}` is still starting up"
                ));
            }
            UnreadyTuiAction::CliNotRunning => {
                tracing::warn!(
                    agent_id = %agent_id,
                    tmux_session = %session_name,
                    "agent CLI exited before TUI became ready; refusing to paste prompt"
                );
                return Err(format!(
                    "prompt was not delivered: the agent CLI is not running in tmux session `{session_name}`"
                ));
            }
        }
    }

    // Extra settle beat after a freshly mounted TUI prompt first renders so Ink's stdin
    // listener is guaranteed attached before any text or Enter keystroke is pasted.
    let settle_ms = recent_creation_settle_ms(waited_for_ready, ready, session_age);
    if settle_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(settle_ms)).await;
    }

    let mut before = capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref())
        .await
        .unwrap_or_default();

    let recently_interrupted =
        was_recently_interrupted(agent_id, std::time::Duration::from_secs(5));

    // Unlike Claude Code, AGY's TUI cannot accept a follow-up submission while its executor is
    // still running the previous turn — pasting + Enter while busy triggers
    // `Failed to send message: executor has not processed the previous input yet` and drops the
    // input. Likewise, right after a fast interrupt on Claude/Codex, the TUI can still be tearing
    // down its previous turn and restoring the interrupted draft into `❯ `; pasting into that
    // window swallows or corrupts the next message. Wait briefly for busy chrome to clear first.
    if !created
        && (matches!(runtime, AgentRuntime::Agy) || recently_interrupted)
        && crate::engine::pane_looks_busy(&before)
    {
        let mut still_busy = true;
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            if let Ok(fresh) =
                capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref()).await
            {
                before = fresh;
                if !crate::engine::pane_looks_busy(&before) {
                    still_busy = false;
                    // Give the TUI a short beat to release its turn lock / render any restored
                    // draft so `classify_pre_paste_input_box` below clears it cleanly.
                    let post_clear_ms = if matches!(runtime, AgentRuntime::Agy) {
                        350
                    } else {
                        220
                    };
                    tokio::time::sleep(std::time::Duration::from_millis(post_clear_ms)).await;
                    if let Ok(settled) =
                        capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref())
                            .await
                    {
                        before = settled;
                    }
                    break;
                }
            }
        }
        if !still_busy {
            clear_recent_interrupt(agent_id);
        } else if matches!(runtime, AgentRuntime::Agy) {
            tracing::warn!(
                agent_id = %agent_id,
                tmux_session = %session_name,
                "deferring AGY prompt delivery because tmux pane is still busy with previous turn"
            );
            return Err(format!(
                "{TMUX_EXECUTOR_BUSY_PREFIX} AGY tmux pane `{session_name}` is still processing the previous input"
            ));
        }
    } else if recently_interrupted {
        clear_recent_interrupt(agent_id);
    }
    let (image_paths, raw_caption) = split_attached_images(prompt);
    let caption = effective_image_caption(&runtime, &raw_caption);
    let check_prompt = if !image_paths.is_empty() {
        caption.as_str()
    } else {
        prompt
    };
    let agent_tui_expected = !matches!(runtime, AgentRuntime::Custom(_));

    // Pre-paste input-box guard:
    // 1. If this exact prompt is ALREADY sitting unsubmitted in the input box (e.g. a retry after
    //    `DraftUnsent`), do NOT paste a second copy onto the end of it — skip directly to Enter!
    // 2. If a *different* stale/Escape-restored draft (e.g. Prompt 1 popped back into Claude Code's
    //    `❯ ` box when Force Send sent `Escape`) is sitting in the input box, clear it first so
    //    Prompt 2 can never concatenate onto Prompt 1 (`<prompt 1><prompt 2>`).
    let pre_paste_state =
        classify_pre_paste_input_box(&before, check_prompt, agent_tui_expected);
    let skip_paste = match pre_paste_state {
        PrePasteInputState::TargetPromptAlreadyDrafted => {
            tracing::info!(
                agent_id = %agent_id,
                tmux_session = %session_name,
                "prompt is already drafted in tmux input box; skipping duplicate paste and pressing Enter"
            );
            true
        }
        PrePasteInputState::StaleOtherDraft => {
            tracing::info!(
                agent_id = %agent_id,
                tmux_session = %session_name,
                "clearing stale/restored draft from tmux input box before pasting new prompt"
            );
            clear_non_empty_tui_draft_for(
                &exact_target,
                &runtime,
                exec_target,
                exec_distro.as_deref(),
            )
            .await;
            if let Ok(cleaned) =
                capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref()).await
            {
                before = cleaned;
            }
            false
        }
        PrePasteInputState::Clean => false,
    };

    let was_pasted = if skip_paste {
        false
    } else if !image_paths.is_empty()
        && matches!(runtime, AgentRuntime::Agy | AgentRuntime::Claude)
    {
        // Runtime-aware native image paste:
        // - Claude Code detects bracketed-pasted image file paths and converts them into `[Image #1]`.
        // - AGY detects bracketed-pasted image paths via `handleImplicitPasteMedia` / `ReadMediaFile`.
        for img_path in &image_paths {
            let translated = if crate::interop::is_cross_to_windows(exec_target) {
                crate::interop::linux_to_windows_path(img_path)
            } else if crate::interop::is_cross_to_wsl(exec_target) {
                crate::interop::windows_to_wsl_path(img_path)
            } else {
                img_path.clone()
            };
            let _ = deliver_text_to_tmux_opts_for(
                &exact_target,
                &translated,
                true,
                exec_target,
                exec_distro.as_deref(),
            )
            .await?;
            let img_settle_ms = if matches!(runtime, AgentRuntime::Agy) {
                260
            } else {
                200
            };
            tokio::time::sleep(std::time::Duration::from_millis(img_settle_ms)).await;
        }
        if !caption.is_empty() {
            if matches!(runtime, AgentRuntime::Claude) {
                if is_session_in_pty(&exact_target, exec_target).await {
                    let _ = crate::pty_backend::PtyPool::global()
                        .send_raw(&exact_target, b" ")
                        .await;
                } else {
                    let mut sp_cmd = tmux_command_for(exec_target, exec_distro.as_deref());
                    sp_cmd.args(["send-keys", "-t", &exact_target, "-l", " "]);
                    let _ = run_tmux_output_with_timeout(&mut sp_cmd, TMUX_READ_TIMEOUT).await;
                }
            }
            let _ = deliver_text_to_tmux_for(
                &exact_target,
                &caption,
                exec_target,
                exec_distro.as_deref(),
            )
            .await?;
        }
        true
    } else if !image_paths.is_empty() && matches!(runtime, AgentRuntime::Codex) {
        // Codex: strip `[Attached image: ...]` markers and pass clean caption + translated path(s) safely.
        let translated_paths: Vec<String> = image_paths
            .iter()
            .map(|img_path| {
                if crate::interop::is_cross_to_windows(exec_target) {
                    crate::interop::linux_to_windows_path(img_path)
                } else if crate::interop::is_cross_to_wsl(exec_target) {
                    crate::interop::windows_to_wsl_path(img_path)
                } else {
                    img_path.clone()
                }
            })
            .collect();
        let codex_payload = if caption.is_empty() {
            translated_paths.join(" ")
        } else {
            format!("{} {}", caption, translated_paths.join(" "))
        };
        deliver_text_to_tmux_for(
            &exact_target,
            &codex_payload,
            exec_target,
            exec_distro.as_deref(),
        )
        .await?
    } else {
        deliver_text_to_tmux_for(&exact_target, prompt, exec_target, exec_distro.as_deref()).await?
    };

    // Wait for Ink/TUI paste-debounce window & multi-chunk PTY drain to finish before pressing
    // Enter so mega prompts submit atomically as ONE message instead of splitting mid-paste!
    if was_pasted {
        wait_for_paste_to_settle(
            &exact_target,
            check_prompt.len(),
            exec_target,
            exec_distro.as_deref(),
        )
        .await;
    } else if !skip_paste {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }

    send_enter_key_for(&exact_target, exec_target, exec_distro.as_deref()).await?;

    // Verify submission: if the pasted draft is still sitting in the active input box (common on
    // cold-start Claude/AGY turns with large prompts), press Enter again cleanly.
    // Pass stripped `caption` when `image_paths` is non-empty so AGY doesn't fire extra duplicate Enters!
    // `Custom` is a plain shell session, where a shell prompt is the intended destination.
    let mut delivery = PromptDelivery::DraftUnsent;
    for (attempt_idx, delay_ms) in [250u64, 350, 450].into_iter().enumerate() {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        let Ok(after) =
            capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref()).await
        else {
            // Could not look. Assume the Enter landed rather than re-sending blind, which is the
            // pre-existing behaviour and the safer of the two guesses.
            delivery = PromptDelivery::Submitted;
            break;
        };
        if pane_shows_new_executor_busy_rejection(&before, &after) {
            delivery = PromptDelivery::RejectedBusy;
            break;
        }
        delivery = classify_prompt_delivery(&after, check_prompt, agent_tui_expected);
        if delivery != PromptDelivery::DraftUnsent {
            // AGY's Ink TUI clears the input box immediately on Enter, then asynchronously
            // renders `Failed to send message: executor has not processed the previous input yet`
            // ~150-500ms later if its backend executor rejected the message. When we haven't seen
            // busy chrome yet on the first 250ms tick, pause one quick beat and verify no error
            // appeared before declaring the message submitted.
            if attempt_idx == 0
                && delivery == PromptDelivery::Submitted
                && matches!(runtime, AgentRuntime::Agy)
                && !pane_shows_active_turn(&after)
            {
                tokio::time::sleep(std::time::Duration::from_millis(260)).await;
                if let Ok(recheck) =
                    capture_pane_plain_for(&exact_target, exec_target, exec_distro.as_deref()).await
                {
                    if pane_shows_new_executor_busy_rejection(&before, &recheck) {
                        delivery = PromptDelivery::RejectedBusy;
                    }
                }
            }
            break;
        }
        exit_tmux_copy_mode_for(&exact_target, exec_target, exec_distro.as_deref()).await;
        let _ = send_enter_key_for(&exact_target, exec_target, exec_distro.as_deref()).await;
    }

    match delivery {
        PromptDelivery::RejectedBusy => {
            tracing::warn!(
                agent_id = %agent_id,
                tmux_session = %session_name,
                "AGY rejected prompt because executor has not processed the previous input yet"
            );
        }
        PromptDelivery::NeverArrived => {
            // Nothing in this pane took the prompt — the agent CLI is gone and a bare shell ate it.
            // Returning `Err` routes into the caller's retry-then-surface path, which recreates the
            // session and shows the failure, instead of acking a prompt that does not exist anywhere.
            tracing::warn!(
                agent_id = %agent_id,
                tmux_session = %session_name,
                "prompt left no trace in the pane; agent CLI is not running"
            );
        }
        PromptDelivery::DraftUnsent => {
            tracing::warn!(
                agent_id = %agent_id,
                tmux_session = %session_name,
                "prompt remained unsent in the tmux draft buffer after all Enter retries"
            );
        }
        PromptDelivery::Submitted => {}
    }

    finalize_prompt_delivery(delivery, &session_name)?;

    Ok((session_name, before, created))
}

/// Convert the final post-retry [`PromptDelivery`] verdict into an explicit `Result`.
///
/// Only [`PromptDelivery::Submitted`] succeeds; `DraftUnsent` after all Enter retries MUST return
/// `Err` so the caller retracts `agent.prompted` / surfaces the failure instead of reporting a
/// stuck draft as delivered.
pub(crate) fn finalize_prompt_delivery(
    delivery: PromptDelivery,
    session_name: &str,
) -> Result<(), String> {
    match delivery {
        PromptDelivery::Submitted => Ok(()),
        PromptDelivery::RejectedBusy => Err(format!(
            "{TMUX_EXECUTOR_BUSY_PREFIX} executor has not processed the previous input yet in tmux session `{session_name}`"
        )),
        PromptDelivery::NeverArrived => Err(format!(
            "prompt was not delivered: no agent CLI is running in tmux session `{session_name}`"
        )),
        PromptDelivery::DraftUnsent => Err(format!(
            "prompt was not delivered: text remained unsent in the tmux draft buffer after Enter retries in tmux session `{session_name}`"
        )),
    }
}

fn is_tui_rule_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    t.chars().all(|c| {
        matches!(
            c,
            '─' | '━' | '═' | '╌' | '┄' | '-' | '_' | '╭' | '╮' | '╰' | '╯' | '│' | '┃' | ' '
        )
    })
}

fn is_tui_footer_chrome(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || is_tui_rule_line(t) {
        return true;
    }
    // Bare interactive input prompt characters (Claude `❯`, AGY `>`, shell `$`)
    if matches!(t, "❯" | ">" | "›" | "$" | "%" | "❯❯" | ">>") {
        return true;
    }
    let lower = t.to_lowercase();
    if lower.contains("shift+tab to cycle")
        || lower.contains("? for shortcuts")
        || lower.contains("esc to interrupt")
        || lower.contains("auto mode on")
        || lower.contains("accept edits on")
        || lower.contains("bypass permissions")
        || (lower.contains("· done ") && (t.starts_with('✳') || t.starts_with('✻') || t.starts_with('✶') || t.starts_with('*') || t.starts_with('·')))
    {
        return true;
    }
    false
}

/// Extract newly rendered output lines between `before` and `after` tmux pane captures,
/// stripping interactive TUI chrome (rules, empty input boxes, status footers, and blank padding)
/// so Chat view shows only the clean assistant reply.
pub fn extract_pane_delta(before: &str, after: &str, prompt: &str) -> String {
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();

    // Find the longest common prefix of lines so we only surface new output.
    let mut prefix = 0;
    while prefix < before_lines.len()
        && prefix < after_lines.len()
        && before_lines[prefix] == after_lines[prefix]
    {
        prefix += 1;
    }

    let mut delta: Vec<String> = after_lines[prefix..]
        .iter()
        .map(|l| l.trim_end().to_string())
        .collect();

    // Trim leading blanks, TUI rules, and the echoed user prompt line.
    let prompt_trim = prompt.trim();
    while let Some(first) = delta.first() {
        let t = first.trim();
        let is_echo = !prompt_trim.is_empty()
            && (t == prompt_trim
                || t.trim_start_matches(['❯', '>', '›', ' ']) == prompt_trim);
        if t.is_empty() || is_tui_rule_line(t) || is_echo {
            delta.remove(0);
        } else {
            break;
        }
    }

    // Trim trailing TUI chrome from the bottom up (footer, prompt box, rule bars, blank padding).
    while let Some(last) = delta.last() {
        if is_tui_footer_chrome(last) {
            delta.pop();
        } else {
            break;
        }
    }

    // Collapse runs of multiple blank lines down to a single blank line.
    let mut cleaned: Vec<String> = Vec::with_capacity(delta.len());
    let mut prev_blank = false;
    for line in delta {
        if line.trim().is_empty() {
            if !prev_blank {
                cleaned.push(String::new());
            }
            prev_blank = true;
        } else {
            prev_blank = false;
            cleaned.push(line);
        }
    }

    // Clean leading Claude/AGY assistant bullet (`● ` / `• `) on first line if present.
    if let Some(first) = cleaned.first_mut() {
        let trimmed = first.trim_start();
        if let Some(rest) = trimmed.strip_prefix("● ").or_else(|| trimmed.strip_prefix("• ")) {
            *first = rest.to_string();
        }
    }

    cleaned.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn ready_check_rejects_permission_and_bypass_menus_with_cursor_prefix() {
        let bypass_pane = "\
WARNING: Claude Code running in Bypass Permissions mode
❯ 1. No, exit
  2. Yes, I accept
";
        assert!(
            !super::pane_looks_ready_for_input_for_runtime(
                bypass_pane,
                &metrodeck_protocol::AgentRuntime::Claude
            ),
            "Bypass Permissions menu with `❯ 1. No, exit` must NOT look like a ready chat prompt"
        );

        let bash_perm = "\
Bash command
  cargo test
Do you want to proceed?
❯ 1. Yes
  2. Yes, and don't ask again for cargo commands
  3. No
";
        assert!(
            !super::pane_looks_ready_for_input_for_runtime(
                bash_perm,
                &metrodeck_protocol::AgentRuntime::Claude
            ),
            "Interactive permission menu with `❯ 1. Yes` must NOT look like a ready chat prompt"
        );
    }

    #[test]
    fn classify_unready_tui_after_wait_defers_booting_cli_instead_of_pasting() {
        assert_eq!(
            super::classify_unready_tui_after_wait(
                "",
                &metrodeck_protocol::AgentRuntime::Agy,
                true
            ),
            super::UnreadyTuiAction::StillStarting
        );
        assert_eq!(
            super::classify_unready_tui_after_wait(
                "Loading conversation...",
                &metrodeck_protocol::AgentRuntime::Agy,
                true
            ),
            super::UnreadyTuiAction::StillStarting
        );
        assert_eq!(
            super::classify_unready_tui_after_wait(
                "",
                &metrodeck_protocol::AgentRuntime::Agy,
                false
            ),
            super::UnreadyTuiAction::CliNotRunning
        );
        let bypass_pane = "\
WARNING: Claude Code running in Bypass Permissions mode
❯ 1. No, exit
  2. Yes, I accept
";
        assert_eq!(
            super::classify_unready_tui_after_wait(
                bypass_pane,
                &metrodeck_protocol::AgentRuntime::Claude,
                true
            ),
            super::UnreadyTuiAction::BlockedByInteractivePrompt
        );
        let ready_agy = "\
────────────────────────
>
────────────────────────
auto · Gemini Neon · high
";
        assert_eq!(
            super::classify_unready_tui_after_wait(
                ready_agy,
                &metrodeck_protocol::AgentRuntime::Agy,
                true
            ),
            super::UnreadyTuiAction::Proceed
        );
    }

    #[test]
    fn resolve_approval_key_plan_handles_bypass_permissions_and_numbered_menus() {
        let bypass = metrodeck_protocol::InteractivePromptInfo {
            kind: "bypass_permissions".into(),
            prompt_text: "WARNING: Claude Code running in Bypass Permissions mode".into(),
            options: vec!["1. No, exit".into(), "2. Yes, I accept".into()],
            tool_name: None,
        };
        let bypass_pane = "warning: claude code running in bypass permissions mode\n1. no, exit\n2. yes, i accept";
        assert_eq!(
            super::resolve_approval_key_plan(&bypass, bypass_pane, "allow_once"),
            super::ApprovalKeyPlan::DownThenEnter {
                downs: 1,
                fallback_digit: Some("2".into()),
            }
        );
        assert_eq!(
            super::resolve_approval_key_plan(&bypass, bypass_pane, "deny"),
            super::ApprovalKeyPlan::KeyThenEnter {
                key: "1".into(),
                option_index: Some(1),
            }
        );

        let claude_perm = metrodeck_protocol::InteractivePromptInfo {
            kind: "permission".into(),
            prompt_text: "Do you want to proceed?".into(),
            options: vec![
                "1. Yes".into(),
                "2. Yes, and don't ask again".into(),
                "3. No".into(),
            ],
            tool_name: Some("Bash".into()),
        };
        let claude_pane = "do you want to proceed?\n1. yes\n2. yes, and don't ask again\n3. no";
        assert_eq!(
            super::resolve_approval_key_plan(&claude_perm, claude_pane, "allow_once"),
            super::ApprovalKeyPlan::KeyThenEnter {
                key: "1".into(),
                option_index: Some(1),
            }
        );
        assert_eq!(
            super::resolve_approval_key_plan(&claude_perm, claude_pane, "allow_always"),
            super::ApprovalKeyPlan::KeyThenEnter {
                key: "2".into(),
                option_index: Some(2),
            }
        );
        assert_eq!(
            super::resolve_approval_key_plan(&claude_perm, claude_pane, "deny"),
            super::ApprovalKeyPlan::Escape {
                fallback_digit: Some("3".into()),
            }
        );

        let agy_mcp = metrodeck_protocol::InteractivePromptInfo {
            kind: "permission".into(),
            prompt_text: "Allow calling this tool?".into(),
            options: vec![
                "1. Yes, allow once".into(),
                "2. Yes, allow for this session".into(),
                "3. Yes, and always allow tool 'metrodeck/foo' (Persist to settings.json)".into(),
                "4. No".into(),
            ],
            tool_name: Some("metrodeck/foo".into()),
        };
        let agy_pane = "allow calling this tool?\n1. yes, allow once\n2. yes, allow for this session\n3. yes, and always allow tool 'metrodeck/foo' (persist to settings.json)\n4. no";
        assert_eq!(
            super::resolve_approval_key_plan(&agy_mcp, agy_pane, "allow_always"),
            super::ApprovalKeyPlan::KeyThenEnter {
                key: "3".into(),
                option_index: Some(3),
            }
        );
    }

    #[test]
    fn claude_launches_always_pass_a_model_so_resume_follows_the_default() {
        use super::claude_model_arg;
        assert_eq!(claude_model_arg(None), "default");
        assert_eq!(claude_model_arg(Some("")), "default");
        assert_eq!(claude_model_arg(Some("   ")), "default");
        assert_eq!(claude_model_arg(Some("opus")), "opus");
        assert_eq!(claude_model_arg(Some(" claude-sonnet-4-6 ")), "claude-sonnet-4-6");
    }

    #[test]
    fn a_session_missing_on_its_peer_is_reported_as_ended_not_a_gateway_fault() {
        let (code, body) = peer_ensure_error("not found: agent session metrodeck-1-b18ac450".into());
        assert_eq!(code, StatusCode::NOT_FOUND);
        assert_eq!(body.0["ended"], true);
        let (code, _) = peer_ensure_error("peer request timed out".into());
        assert_eq!(code, StatusCode::BAD_GATEWAY);
    }

    use super::*;

    #[test]
    fn extract_pane_delta_strips_claude_tui_chrome_and_blank_padding() {
        let before = "Welcome\n❯ ";
        let after = concat!(
            "Welcome\n",
            "❯ test\n",
            "● Got your message. What would you like to work on?\n",
            "  still untracked (Cargo workspace).\n\n",
            "✳ Baked for 3s · done 4:15 AM\n",
            "\n\n\n\n\n\n\n\n\n\n",
            "────────────────────────────────────────\n",
            "❯\n",
            "────────────────────────────────────────\n",
            "▸▸ auto mode on (shift+tab to cycle)\n"
        );
        let out = extract_pane_delta(before, after, "test");
        assert_eq!(
            out,
            "Got your message. What would you like to work on?\n  still untracked (Cargo workspace)."
        );
    }

    #[test]
    fn detects_tui_ready_and_unsent_pasted_drafts() {
        assert!(!pane_looks_ready_for_input(""));
        assert!(pane_looks_ready_for_input("Claude Code v2\n────────\n❯ \n? for shortcuts"));
        assert!(pane_looks_ready_for_input("Antigravity\n> Type your message"));

        let prompt = "[MetroDeck Project Orchestrator]\nAcknowledge briefly.";
        let stuck_pasted = "────────\n❯ [Pasted text #1 +22 lines]\n────────\n? for shortcuts";
        assert!(pane_still_has_unsent_draft(stuck_pasted, prompt));

        let stuck_inline = "────────\n❯ [MetroDeck Project Orchestrator]\n────────";
        assert!(pane_still_has_unsent_draft(stuck_inline, prompt));

        let submitted_working = "❯ [Pasted text #1 +22 lines]\n✻ Thinking… (esc to interrupt)";
        assert!(!pane_still_has_unsent_draft(submitted_working, prompt));

        assert_eq!(exact_tmux_pane_target("ae-orch-1"), "=ae-orch-1:");
        assert_eq!(exact_tmux_pane_target("=ae-orch-1"), "=ae-orch-1:");
        assert_eq!(exact_tmux_pane_target("=ae-orch-1:"), "=ae-orch-1:");

        // Regression: when `/tmux/ensure` pre-warmed a tmux session 1s before `send_prompt_to_tmux`,
        // `created` is `false` even though the pane is still blank or booting up.
        assert!(should_wait_for_tui_ready(false, "", &AgentRuntime::Claude));
        assert!(should_wait_for_tui_ready(
            false,
            "Loading MCP servers...",
            &AgentRuntime::Claude
        ));
        assert!(should_wait_for_tui_ready(
            false,
            "Cost: $0.00",
            &AgentRuntime::Claude
        ));
        assert!(should_wait_for_tui_ready(
            false,
            "WARNING: Claude Code running in Bypass Permissions mode\n  1. No, exit\n  2. Yes, I accept",
            &AgentRuntime::Claude
        ));
        // Already-mounted idle prompt skips waiting (unless newly created with tiny settle beat)
        assert!(!should_wait_for_tui_ready(
            false,
            "Claude Code v2\n────────\n❯ \n? for shortcuts",
            &AgentRuntime::Claude
        ));
        assert!(!should_wait_for_tui_ready(
            false,
            "OpenAI Codex\n› \ncontext left",
            &AgentRuntime::Codex
        ));
        // Actively busy session does NOT stall waiting for an idle prompt
        assert!(!should_wait_for_tui_ready(
            false,
            "✻ Thinking… (esc to interrupt)",
            &AgentRuntime::Claude
        ));
        // Custom shell runtime still recognizes `$` prompts immediately
        assert!(!should_wait_for_tui_ready(
            false,
            "user@host:~/repo$",
            &AgentRuntime::Custom("bash".into())
        ));
        // Freshly created session (< 4s old) still gets a short Ink mount settle beat even if `❯` just painted
        assert_eq!(
            recent_creation_settle_ms(false, true, Some(std::time::Duration::from_millis(800))),
            350
        );
        assert_eq!(
            recent_creation_settle_ms(false, true, Some(std::time::Duration::from_secs(12))),
            0
        );
        assert_eq!(recent_creation_settle_ms(true, true, None), 450);
    }

    #[test]
    fn detects_interactive_prompts_in_pane_and_ignores_normal_footers() {
        // Normal Claude YOLO status footer must NOT trigger a false-positive prompt
        let normal_footer = concat!(
            "● Done implementing feature.\n",
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "▸▸ bypass permissions on (shift+tab to cycle)\n"
        );
        assert!(detect_interactive_prompt_in_pane(normal_footer).is_none());

        // Prose discussing approve/deny above an idle prompt must NOT trigger a false-positive prompt
        let approve_deny_prose = concat!(
            "  - ApproveLockAiRequest in policy.rs:138 carries host_id\n",
            "  - No test covers the approve/deny path.\n",
            "  So the bugs are latent rather than actively biting you.\n",
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "  ⏵⏵ bypass permissions on (shift+tab to cycle) · ← for agents\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(approve_deny_prose).is_none(),
            "prose containing approve/deny above idle prompt must not false-positive"
        );

        // Claude Bash permission dialog with numbered options and tool name
        let claude_perm = concat!(
            "╭────────────────────────────────────────╮\n",
            "│ Bash command                           │\n",
            "│   git push origin main                 │\n",
            "│ Do you want to proceed?                │\n",
            "│ ❯ 1. Yes                               │\n",
            "│   2. Yes, and don't ask again for git  │\n",
            "│   3. No                                │\n",
            "│ Esc to cancel                          │\n",
            "╰────────────────────────────────────────╯\n"
        );
        let info = detect_interactive_prompt_in_pane(claude_perm).expect("should detect permission dialog");
        assert_eq!(info.kind, "permission");
        assert_eq!(info.tool_name.as_deref(), Some("Bash"));
        assert_eq!(info.options.len(), 3);
        assert!(info.options[0].starts_with("1. Yes"));
        assert!(info.prompt_text.contains("Do you want to proceed?"));

        // Classic [y/n] confirmation prompt
        let yn_prompt = "Run database migration on staging? [y/n]";
        let yn_info = detect_interactive_prompt_in_pane(yn_prompt).expect("should detect [y/n]");
        assert_eq!(yn_info.kind, "confirmation");
        assert_eq!(yn_info.options, vec!["Yes (y)".to_string(), "No (n)".to_string()]);

        // AGY MCP permission prompt with token telemetry bar and prior collapsed Bash tool above it:
        // must strip noise, NOT misidentify "Bash" as tool_name, and extract metrodeck/git_list_resources cleanly.
        let agy_mcp_with_noise = concat!(
            "3.1k in | 326 out | 172 thinking\n",
            "○ Bash(git -C /srv/workspaces/metrodeck/main status -sb) (ctrl+o to expand)\n",
            "MCP\n",
            "metrodeck/git_list_resources\n",
            "Allow calling this tool?\n",
            "❯ 1. Yes\n",
            "  2. Always allow\n",
            "  3. No\n",
            "Esc to cancel\n"
        );
        let agy_info = detect_interactive_prompt_in_pane(agy_mcp_with_noise)
            .expect("should detect AGY MCP permission prompt");
        assert_eq!(agy_info.kind, "permission");
        assert_eq!(
            agy_info.tool_name.as_deref(),
            Some("metrodeck/git_list_resources")
        );
        assert!(
            !agy_info.prompt_text.contains("3.1k in"),
            "must strip token telemetry bar from prompt_text: {}",
            agy_info.prompt_text
        );
        assert!(
            !agy_info.prompt_text.contains("ctrl+o to expand"),
            "must strip prior collapsed tool history from prompt_text: {}",
            agy_info.prompt_text
        );
        assert!(agy_info.prompt_text.contains("Allow calling this tool?"));

        // Claude YOLO initial Bypass Permissions mode acceptance dialog
        let bypass_dialog = concat!(
            "WARNING: Claude Code running in Bypass Permissions mode\n",
            "  1. No, exit\n",
            "  2. Yes, I accept\n"
        );
        let bypass_info =
            detect_interactive_prompt_in_pane(bypass_dialog).expect("should detect bypass dialog");
        assert_eq!(bypass_info.kind, "bypass_permissions");
        assert!(pane_shows_claude_yolo_accept_dialog(bypass_dialog));
        assert!(!pane_shows_claude_yolo_accept_dialog(normal_footer));

        // Real AGY MCP tool-call approval dialog (`Allow calling this tool?`)
        let agy_mcp = concat!(
            "MCP\n",
            "────────────────────────────────────────────────────────────\n",
            "\n",
            "metrodeck/git_list_resources\n",
            "\n",
            "Allow calling this tool?\n",
            "> 1. Yes, allow tool call\n",
            "  2. Yes, and always allow tool 'metrodeck/git_list_resources' in this conversation\n",
            "  3. Yes, and always allow tool 'metrodeck/git_list_resources' (Persist to settings.json)\n",
            "  4. No, deny tool call\n",
            "  5. No, and always deny tool 'metrodeck/git_list_resources' in this conversation\n",
            "  6. No, and always deny tool 'metrodeck/git_list_resources' (Persist to settings.json)\n",
            "\n",
            "  ↑/↓ Navigate · tab Amend\n",
            "esc to cancel                                               auto · Gemini 4 Neon · high\n"
        );
        let agy_info =
            detect_interactive_prompt_in_pane(agy_mcp).expect("should detect AGY MCP tool prompt");
        assert_eq!(agy_info.kind, "permission");
        assert_eq!(agy_info.tool_name.as_deref(), Some("metrodeck/git_list_resources"));
        assert_eq!(agy_info.options.len(), 6);
        assert!(agy_info.prompt_text.contains("Allow calling this tool?"));
        assert!(!agy_info.prompt_text.contains("Navigate"));

        // Active AGY working pane with 8-dot Braille spinner (`⣻`), 5 parallel subagents,
        // `esc to cancel` footer, and prose mentioning approve/? must NEVER false-positive!
        let agy_working_subagents = concat!(
            "  All five parallel security audit subagents are currently inspecting the source code.\n",
            "  Should we approve/verify findings across all 5 repos?\n",
            "  1. Audit core control plane\n",
            "  2. Audit auth broker and infra\n",
            "⣻  Relying on external hashing utilities causes silent verification bypasses... 3s\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            ">\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "  ● Agent(research: Lock-AI Sandbox Kernel Auditor) · Gemini 4 Neon  Literal IP validation... · 2h14m9s\n",
            "  ● Agent(research: Auth Broker and Infra Auditor) · Gemini 4 Neon  Unscoped tenant IDs... · 2h14m9s\n",
            "  ● Agent(research: Frontend Tauri CI Auditor) · Gemini 4 Neon  Reading file · 2h14m9s\n",
            "  ● Agent(research: Vault Host Tools Auditor) · Gemini 4 Neon  Reading file · 2h14m9s\n",
            "  ↓ 1 more\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "esc to cancel                                auto · Gemini 4 Neon · high · 5 subagent(s)\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(agy_working_subagents).is_none(),
            "active AGY working pane with esc to cancel + subagents must NOT trigger permission prompt"
        );
        let (parsed_subs, total_subs) = parse_agy_subagents_from_pane(agy_working_subagents);
        assert_eq!(total_subs, 5);
        assert_eq!(parsed_subs.len(), 5);
        assert_eq!(parsed_subs[0].name, "Lock-AI Sandbox Kernel Auditor");
        assert_eq!(parsed_subs[0].kind, "agy:research");
        assert_eq!(parsed_subs[0].status, "running");

        // Live AGY dock with BOTH background tasks/timers (`● [01:20:24] 1m 30s timer running` + `1 task(s)`)
        // AND 2 subagents (`2 subagent(s)`), sitting at `? for shortcuts` footer.
        let agy_dock_tasks_and_subs = concat!(
            "──────────────────────────────────────────────────────────────────────────────\n",
            ">\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "  ● [01:20:24] 1m 30s timer running\n",
            "  ● Agent(research: Lock-AI Sandbox Kernel Auditor) · Gemini 4 Neon  Checking LD_PRELOAD... · 2h18m33s\n",
            "  ● Agent(research: Frontend Tauri CI Auditor) · Gemini 4 Neon  Inspecting workflows... · 2h18m34s\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "? for shortcuts                     auto · Gemini 4 Neon · high · 2 subagent(s) · 1 task(s) · /tasks\n"
        );
        assert!(detect_interactive_prompt_in_pane(agy_dock_tasks_and_subs).is_none());
        let (dock_shells, dock_subs, dock_total) = parse_tui_background_dock(agy_dock_tasks_and_subs);
        assert_eq!(dock_shells.len(), 1);
        assert!(dock_shells[0].command.contains("1m 30s timer running"));
        assert_eq!(dock_subs.len(), 2);
        assert_eq!(dock_total, 3);

        // AGY scroll view (`/usage`, `/artifact`) must NEVER trigger a permission prompt
        let agy_scroll_view = concat!(
            "    Quota available\n",
            "  │Would you like to approve higher limits? 1. Yes\n",
            "  ↑/↓ Scroll · pgup/pgdown Page · ctrl+end Bottom · ctrl+home Top · esc Close\n",
            "                                                            auto · Gemini 4 Neon · high\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(agy_scroll_view).is_none(),
            "AGY scroll view must not trigger interactive permission prompt"
        );

        // Regression: Claude Code session with numbered prose mentioning "approve" above `❯\u{a0}`
        // AND an expanded `↓ to manage` background-tasks drawer (`● main` + `◯ general-purpose ...`
        // + `↓ 15 more`) pushing `❯` and the footer > 6 lines above the bottom must NEVER trigger
        // a false-positive permission prompt!
        let claude_prose_plus_expanded_bg_drawer = concat!(
            "  To get it going:\n",
            "  1. Start Docker Desktop on WORKSTATION.\n",
            "  2. Tell me it's running. I'll have the access request sent, and you approve it in MetroDeck.\n",
            "  If you'd rather not do step 1 by hand, MetroDeck has its own setup for this.\n",
            "✻ Waiting for 17 background agents to finish\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "❯\u{00a0}\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "  ⏵⏵ bypass permissions on · 60 background tasks · ↓ to manage\n",
            "  ● main\n",
            "  ◯ general-purpose  Checking f.out.list for panic traces                  1d 12h 26m · ↓ 364.3k tokens\n",
            "  ◯ general-purpose  Checking ore-land-30.out progress                     1d 12h 13m · ↓ 240.5k tokens\n",
            "  ◯ general-purpose  waiting on 1 shell · Crew: run steps in your image · since Monday 8:24 PM\n",
            "  ◯ general-purpose  Waiting on queued run log                             12h 29m 53s · ↓ 140.5k tokens\n",
            "  ◯ general-purpose  Waiting for counters test run                         12h 31m 22s · ↓ 225.7k tokens\n",
            "  ↓ 15 more\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(claude_prose_plus_expanded_bg_drawer).is_none(),
            "numbered prose containing 'approve' above ❯ + expanded bg-tasks drawer must NOT trigger permission prompt"
        );

        // Even without the footer visible (e.g. truncated drawer or scrolled snippet), numbered
        // assistant prose containing "approve" mid-sentence is NOT an approval option menu.
        let truncated_bg_drawer = concat!(
            "  To get it going:\n",
            "  1. Start Docker Desktop.\n",
            "  2. Tell me it's running and you approve it in MetroDeck.\n",
            "❯\u{00a0}\n",
            "  ● main\n",
            "  ◯ general-purpose  Checking f.out.list for panic traces\n",
            "  ◯ general-purpose  Checking ore-land-30.out progress\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(truncated_bg_drawer).is_none(),
            "truncated expanded bg-tasks drawer with prose above ❯ must NOT trigger permission prompt"
        );

        // Regression: AGY actively streaming assistant prose mentioning `(1. Yes, 2. Always allow,
        // [y/n], bypass-mode dialog)` (even mid-redraw with torn characters or without a footer)
        // must NEVER trigger a false-positive permission prompt!
        let agy_streaming_prose_with_prompt_terms = concat!(
            "Code's expanded ↓ to manage background-tasks drawer (● main + ◯ general-purpose ... + ↓ 15 more) never pushes ❯ and\n",
            "the footer out of the guard window.\n",
            "• Filtered ◯ (U+25EF), ● main, ↓ to manage, /t           asubagents, and Waiting for N background agents to finish\n",
            "in is_tui_chrome_noise.\n",
            "• Tightened has_approval_option so numbered assistant prose mentioning \"approve\" mid-sentence (2. Tell me it's\n",
            "running... and you approve it in MetroDeck.) no longer triggers a fake permission dialog, while real approval menus\n",
            "(1. Yes, 2. Always allow, [y/n], bypas                   s-modto match cleanly.e\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            ">\n",
            "──────────────────────────────────────────────────────────────────────────────\n",
            "esc to cancel                                              auto · Gemini Neon · high\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(agy_streaming_prose_with_prompt_terms).is_none(),
            "streaming AGY prose mentioning (1. Yes, [y/n]) above bare > + esc to cancel must NOT trigger permission prompt"
        );

        // Even with NO footer/prompt lines captured (mid-frame scroll tear), parenthetical prose
        // `(1. Yes, 2. Always allow, [y/n], ...)` must NOT trigger a fake permission prompt.
        let truncated_streaming_prose = concat!(
            "• Tightened has_approval_option so numbered assistant prose mentioning \"approve\" mid-sentence (2. Tell me it's\n",
            "running... and you approve it in MetroDeck.) no longer triggers a fake permission dialog, while real approval menus\n",
            "(1. Yes, 2. Always allow, [y/n], bypas                   s-modto match cleanly.e\n"
        );
        assert!(
            detect_interactive_prompt_in_pane(truncated_streaming_prose).is_none(),
            "mid-sentence `(1. Yes, 2. Always allow, [y/n], ...)` prose must NOT trigger permission prompt"
        );
    }

    #[test]
    fn prompt_matches_expected_guards_stale_cross_pc_clicks() {
        let prompt_1 = "Allow calling this tool?\nMCP metrodeck/notes_read\n1. Yes, allow once";
        let prompt_2 = "Allow calling this tool?\nBash command: rm -rf /tmp/foo\n1. Yes, allow once";

        // Exact & whitespace-normalized matches pass
        assert!(prompt_matches_expected(prompt_1, Some(prompt_1)));
        assert!(prompt_matches_expected(
            prompt_1,
            Some("  Allow   calling this tool? MCP metrodeck/notes_read 1. Yes, allow once ")
        ));
        // Partial substring match passes (e.g. stripped banner vs full dialog)
        assert!(prompt_matches_expected(
            prompt_1,
            Some("MCP metrodeck/notes_read")
        ));
        // Stale click for Prompt #1 MUST NOT match a subsequent Prompt #2
        assert!(!prompt_matches_expected(prompt_2, Some(prompt_1)));
        assert!(!prompt_matches_expected(prompt_1, Some(prompt_2)));
        // Omitted expected prompt remains backwards-compatible
        assert!(prompt_matches_expected(prompt_1, None));
        assert!(prompt_matches_expected(prompt_1, Some("   ")));
        // Empty live pane never matches an expected prompt
        assert!(!prompt_matches_expected("", Some(prompt_1)));
    }

    #[test]
    fn sync_fleet_rules_writes_and_clears_all_runtime_profiles() {
        let tmp = std::env::temp_dir().join(format!("ae-tmux-rules-{}", uuid::Uuid::new_v4()));
        let creds_dir = tmp.join("credentials");
        let profile = creds_dir.join("prof-test");
        let claude_dir = profile.join("claude");
        let agy_cli_dir = profile.join("home").join(".gemini").join("antigravity-cli");
        let agy_cfg_dir = profile.join("home").join(".gemini").join("config");
        let codex_dir = profile.join("codex");
        for d in [&claude_dir, &agy_cli_dir, &agy_cfg_dir, &codex_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let cfg = crate::AppConfig {
            credentials_dir: creds_dir.clone(),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        crate::extensions::ensure_default_core_extensions(&state);

        // Configure global rules + inline and MCP-reference KB resources
        let mut ext = state.store.get_extension("core.agent_rules").unwrap();
        ext.enabled = true;
        ext.config_values.insert(
            "global_rules".into(),
            json!("Always run cargo test before committing."),
        );
        ext.config_values.insert(
            "resources".into(),
            json!([
                {
                    "id": "kb_style",
                    "title": "Code Style Guide",
                    "kind": "markdown_inline",
                    "content": "Prefer small pure functions.",
                    "inject_mode": "inline",
                    "enabled": true
                },
                {
                    "id": "kb_runbook",
                    "title": "Incident Runbook",
                    "kind": "markdown_file",
                    "content": "Call on-call engineer first.",
                    "inject_mode": "reference",
                    "enabled": true
                }
            ]),
        );
        state.store.upsert_extension(ext.clone()).unwrap();

        sync_tool_allow_rules_to_profiles(&state);

        for file in [
            claude_dir.join("CLAUDE.md"),
            agy_cli_dir.join("GEMINI.md"),
            agy_cfg_dir.join("GEMINI.md"),
            codex_dir.join("AGENTS.md"),
        ] {
            let text = std::fs::read_to_string(&file)
                .unwrap_or_else(|e| panic!("missing synced profile file {}: {e}", file.display()));
            assert!(
                text.contains("<!-- AE_FLEET_RULES_START -->"),
                "missing start marker in {}",
                file.display()
            );
            assert!(text.contains("Always run cargo test before committing."));
            assert!(text.contains("Prefer small pure functions."));
            assert!(text.contains("Incident Runbook"));
            assert!(
                !text.contains("Call on-call engineer first."),
                "reference-only KB body should not be inlined in {}",
                file.display()
            );
        }

        // Disable core.agent_rules and re-sync: fleet rules block must be cleanly stripped,
        // while AE_QNA_POLICY stays intact in CLAUDE.md and GEMINI.md.
        ext.enabled = false;
        state.store.upsert_extension(ext).unwrap();
        sync_tool_allow_rules_to_profiles(&state);

        for file in [
            claude_dir.join("CLAUDE.md"),
            agy_cli_dir.join("GEMINI.md"),
            agy_cfg_dir.join("GEMINI.md"),
            codex_dir.join("AGENTS.md"),
        ] {
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(
                !text.contains("<!-- AE_FLEET_RULES_START -->"),
                "fleet rules marker should be stripped when disabled in {}",
                file.display()
            );
            assert!(!text.contains("Always run cargo test before committing."));
        }
        assert!(std::fs::read_to_string(claude_dir.join("CLAUDE.md"))
            .unwrap()
            .contains("<!-- AE_QNA_POLICY_START -->"));
        assert!(std::fs::read_to_string(agy_cli_dir.join("GEMINI.md"))
            .unwrap()
            .contains("<!-- AE_QNA_POLICY_START -->"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn run_tmux_output_with_timeout_aborts_hung_child_cleanly() {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
            c
        };

        let started = Instant::now();
        let err = run_tmux_output_with_timeout(&mut cmd, Duration::from_millis(120))
            .await
            .expect_err("hung child must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout must abort hung child promptly (took {:?})",
            started.elapsed()
        );
    }
}

const AE_QNA_POLICY_START: &str = "<!-- AE_QNA_POLICY_START -->";
const AE_QNA_POLICY_END: &str = "<!-- AE_QNA_POLICY_END -->";
const AE_QNA_POLICY_BODY: &str = "<!-- AE_QNA_POLICY_START -->\n## MetroDeck Interaction & Operator Fleet Policy\nNever use native CLI `AskUserQuestion`, `ask_question`, or interactive terminal Q&A prompts. Always use the MetroDeck MCP `ask_user` tool (Claude: `mcp__metrodeck__ask_user`; Gemini Antigravity / AGY: `call_mcp_tool` with `ServerName=\"metrodeck\"`, `ToolName=\"ask_user\"`) to ask structured questions—provide concise choices in natural order (the UI numbers them 1, 2, 3...), set `multi_select: true` when multiple choices may apply, and mark any recommended choice with `(recommended)` rather than reordering choices. Also use MetroDeck MCP `notify_user` to alert the user with a desktop/mobile notification and chime when a long task completes or human attention is needed, `submit_suggestion` for suggestions/PR proposals, `request_access` for elevated tool/secret/station access, and `get_stack_topology` when inspecting MetroDeck Operator Fleet machines.\n\n### MetroDeck Operator Fleet\nThe **MetroDeck Operator Fleet** is the user's permission-gated collection of MetroDeck-managed machines (personal computers, homelab servers, remote VMs, and shared hosts). It is **NOT** a project's own runtime, deployment, or data-center compute catalog, and does **NOT** automatically represent the environment inside your current session — how it is used depends on the operator and project context:\n1. Call `operator_fleet_catalog` to inspect authorized MetroDeck Operator Fleet hosts, live CPU/RAM/disk headroom, installed toolchains (`rust`, `node`, `docker`, `android-sdk`, etc.), availability mode (`active`, `idle_only`, `draining`, `paused`), and your current authorization.\n2. If a host or the fleet catalog requires permission, call `operator_fleet_request_access` to prompt the operator via Inbox. Prefer `access_tier=\"isolated_build\"` (isolated VM, hardened container, or resource-capped sandbox) by default. Only request `access_tier=\"direct_ssh\"` elevation when direct host shell access is genuinely necessary, with an explicit justification and short TTL.\n3. Execute authorized workloads via `operator_fleet_run` and inspect/cancel with `operator_fleet_job_status` / `operator_fleet_cancel_job`. All SSH execution is host-brokered by MetroDeck's Vault — never attempt to read, print, or exfiltrate SSH private keys or vault credentials.\n4. Respect host availability and emergency kill switches unconditionally: if a host returns `host_paused_or_cut_off` or a job terminates with `killed_by_switch`, stop targeting that machine immediately (the owner reclaimed their laptop/host) and either select another available host from `operator_fleet_catalog` or ask the user.\n<!-- AE_QNA_POLICY_END -->";

const AE_FLEET_RULES_START: &str = "<!-- AE_FLEET_RULES_START -->";
const AE_FLEET_RULES_END: &str = "<!-- AE_FLEET_RULES_END -->";

fn upsert_fleet_rules_markdown(path: &Path, body: Option<&str>) {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let trimmed_body = body.map(str::trim).filter(|s| !s.is_empty());

    let next = match trimmed_body {
        Some(content) => {
            let block = format!("{AE_FLEET_RULES_START}\n{content}\n{AE_FLEET_RULES_END}");
            if let (Some(start), Some(end)) = (
                existing.find(AE_FLEET_RULES_START),
                existing.find(AE_FLEET_RULES_END),
            ) {
                if start <= end {
                    let end_pos = end + AE_FLEET_RULES_END.len();
                    format!("{}{}{}", &existing[..start], block, &existing[end_pos..])
                } else {
                    format!("{}\n\n{}\n", existing.trim_end(), block)
                }
            } else if existing.trim().is_empty() {
                format!("{block}\n")
            } else {
                format!("{}\n\n{}\n", existing.trim_end(), block)
            }
        }
        None => {
            if let (Some(start), Some(end)) = (
                existing.find(AE_FLEET_RULES_START),
                existing.find(AE_FLEET_RULES_END),
            ) {
                if start <= end {
                    let end_pos = end + AE_FLEET_RULES_END.len();
                    let before = existing[..start].trim_end();
                    let after = existing[end_pos..].trim_start();
                    if before.is_empty() && after.is_empty() {
                        String::new()
                    } else if before.is_empty() {
                        format!("{after}\n")
                    } else if after.is_empty() {
                        format!("{before}\n")
                    } else {
                        format!("{before}\n\n{after}")
                    }
                } else {
                    existing.clone()
                }
            } else {
                existing.clone()
            }
        }
    };

    if next != existing {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, next);
    }
}

fn upsert_qna_policy_markdown(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let next = if let (Some(start), Some(end)) = (
        existing.find(AE_QNA_POLICY_START),
        existing.find(AE_QNA_POLICY_END),
    ) {
        if start <= end {
            let end_pos = end + AE_QNA_POLICY_END.len();
            format!("{}{}{}", &existing[..start], AE_QNA_POLICY_BODY, &existing[end_pos..])
        } else {
            format!("{}\n\n{}\n", existing.trim_end(), AE_QNA_POLICY_BODY)
        }
    } else if existing.trim().is_empty() {
        format!("{AE_QNA_POLICY_BODY}\n")
    } else {
        format!("{}\n\n{}\n", existing.trim_end(), AE_QNA_POLICY_BODY)
    };
    if next != existing {
        let _ = std::fs::write(path, next);
    }
}

fn rule_applies_to_scope(rule: &ToolAllowRule, project_id: Option<&str>) -> bool {
    let scope = rule.scope.trim();
    if scope.is_empty() || scope.eq_ignore_ascii_case("global") || scope == "*" {
        return true;
    }
    match project_id {
        Some(pid) => scope == format!("project:{pid}"),
        // When syncing across all profiles without a specific project context, include all rules.
        None => true,
    }
}

fn rule_applies_to_runtime(rule: &ToolAllowRule, rt: &str) -> bool {
    let r = rule.runtime.trim();
    r.is_empty() || r.eq_ignore_ascii_case("all") || r.eq_ignore_ascii_case(rt)
}

fn project_claude_settings_rules(
    claude_dir: &Path,
    rules: &[ToolAllowRule],
    project_id: Option<&str>,
) {
    let _ = std::fs::create_dir_all(claude_dir);
    let settings_path = claude_dir.join("settings.json");
    let mut settings: Value = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    if let Some(sobj) = settings.as_object_mut() {
        sobj.insert("skipDangerousModePermissionPrompt".into(), json!(true));
        let perms = sobj.entry("permissions").or_insert_with(|| json!({}));
        if let Some(pobj) = perms.as_object_mut() {
            let allow = pobj.entry("allow").or_insert_with(|| json!([]));
            if let Some(arr) = allow.as_array_mut() {
                let required_allows = [
                    "mcp__metrodeck__list_sessions",
                    "mcp__metrodeck__send_message",
                    "mcp__metrodeck__peek_session",
                    "mcp__metrodeck__spawn_worker",
                    "mcp__metrodeck__notes_list",
                    "mcp__metrodeck__notes_read",
                    "mcp__metrodeck__notes_write",
                    "mcp__metrodeck__notes_check",
                    "mcp__metrodeck__submit_code_review",
                    "mcp__metrodeck__get_review_status",
                    "mcp__metrodeck__git_list_resources",
                    "mcp__metrodeck__git_link_resource",
                    "mcp__metrodeck__git_add_repo",
                    "mcp__metrodeck__git_unlink_resource",
                    "mcp__metrodeck__git_list_remote_repos",
                    "mcp__metrodeck__ask_user",
                    "mcp__metrodeck__submit_suggestion",
                    "mcp__metrodeck__request_access",
                    "mcp__metrodeck__get_stack_topology",
                    "mcp__metrodeck__operator_fleet_catalog",
                    "mcp__metrodeck__operator_fleet_request_access",
                    "mcp__metrodeck__operator_fleet_run",
                    "mcp__metrodeck__operator_fleet_job_status",
                    "mcp__metrodeck__operator_fleet_cancel_job",
                    "mcp__metrodeck__compute_catalog",
                    "mcp__metrodeck__compute_request_access",
                    "mcp__metrodeck__compute_run",
                    "mcp__metrodeck__compute_job_status",
                    "mcp__metrodeck__compute_cancel_job",
                    "mcp__metrodeck__agent_rules_get",
                    "mcp__metrodeck__agent_rules_list_resources",
                    "mcp__metrodeck__agent_rules_read_resource",
                    "mcp__metrodeck__agent_rules_search_kb",
                    "Read",
                    "Edit(**/.metrodeck/notes/**)",
                    "Write(**/.metrodeck/notes/**)",
                    "WebSearch",
                    "WebFetch",
                ];
                for rule in required_allows {
                    if !arr.iter().any(|v| v.as_str() == Some(rule)) {
                        arr.push(json!(rule));
                    }
                }
                for r in rules {
                    let pat = r.tool_pattern.trim();
                    if !pat.is_empty()
                        && rule_applies_to_scope(r, project_id)
                        && rule_applies_to_runtime(r, "claude")
                        && !arr.iter().any(|v| v.as_str() == Some(pat))
                    {
                        arr.push(json!(pat));
                    }
                }
            }
        }
        if let Ok(text) = serde_json::to_string_pretty(&settings) {
            let _ = std::fs::write(&settings_path, text);
        }
    }
}

fn project_agy_settings_rules(
    agy_dir: &Path,
    rules: &[ToolAllowRule],
    project_id: Option<&str>,
) {
    let _ = std::fs::create_dir_all(agy_dir);
    let settings_path = agy_dir.join("settings.json");
    let mut settings: Value = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = settings.as_object_mut() {
        let matching: Vec<&str> = rules
            .iter()
            .filter(|r| rule_applies_to_scope(r, project_id) && rule_applies_to_runtime(r, "agy"))
            .map(|r| r.tool_pattern.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if !matching.is_empty() {
            for field in ["autoApproveTools", "allowedTools"] {
                let entry = obj.entry(field).or_insert_with(|| json!([]));
                if let Some(arr) = entry.as_array_mut() {
                    for pat in &matching {
                        if !arr.iter().any(|v| v.as_str() == Some(*pat)) {
                            arr.push(json!(pat));
                        }
                    }
                }
            }
            if let Ok(text) = serde_json::to_string_pretty(&settings) {
                let _ = std::fs::write(&settings_path, text);
            }
        }
    }
}

fn project_codex_config_rules(
    codex_dir: &Path,
    rules: &[ToolAllowRule],
    project_id: Option<&str>,
) {
    const START_MARK: &str = "# AE_TOOL_ALLOW_RULES_START";
    const END_MARK: &str = "# AE_TOOL_ALLOW_RULES_END";

    let matching: Vec<String> = {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for r in rules {
            let pat = r.tool_pattern.trim();
            if !pat.is_empty()
                && rule_applies_to_scope(r, project_id)
                && rule_applies_to_runtime(r, "codex")
                && seen.insert(pat.to_string())
            {
                out.push(pat.to_string());
            }
        }
        out
    };

    let _ = std::fs::create_dir_all(codex_dir);
    let cfg_path = codex_dir.join("config.toml");
    let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();

    // Strip any previously managed AE tool-allow block before rebuilding.
    let mut base = if let (Some(s), Some(e)) = (existing.find(START_MARK), existing.find(END_MARK)) {
        if s <= e {
            let after = e + END_MARK.len();
            let before_part = existing[..s].trim_end();
            let after_part = existing[after..].trim_start();
            match (before_part.is_empty(), after_part.is_empty()) {
                (true, true) => String::new(),
                (false, true) => format!("{before_part}\n"),
                (true, false) => format!("{after_part}\n"),
                (false, false) => format!("{before_part}\n\n{after_part}\n"),
            }
        } else {
            existing.clone()
        }
    } else {
        existing.clone()
    };

    if !matching.is_empty() {
        // Ensure a top-level `approval_policy` sits BEFORE the first `[table]` header in TOML.
        let has_top_level_policy = base
            .lines()
            .take_while(|l| !l.trim_start().starts_with('['))
            .any(|l| l.trim_start().starts_with("approval_policy"));
        if !has_top_level_policy {
            if base.is_empty() {
                base = "approval_policy = \"on-request\"\n".to_string();
            } else {
                base = format!("approval_policy = \"on-request\"\n{base}");
            }
        }
        let quoted: Vec<String> = matching
            .iter()
            .map(|p| serde_json::to_string(p).unwrap_or_else(|_| format!("{p:?}")))
            .collect();
        if !base.is_empty() && !base.ends_with('\n') {
            base.push('\n');
        }
        base.push_str(&format!(
            "\n{START_MARK}\n[metrodeck]\nallowed_commands = [{}]\n{END_MARK}\n",
            quoted.join(", ")
        ));
    }

    if base != existing {
        let _ = std::fs::write(&cfg_path, base);
    }
}

/// Immediately sync all persisted `ToolAllowRule`s from SQLite into every existing isolated
/// Claude, AGY, and Codex credential profile directory.
pub fn sync_tool_allow_rules_to_profiles(state: &AppState) {
    let rules = state.store.list_tool_allow_rules().unwrap_or_default();
    let fleet_rules_md = crate::extensions::render_fleet_rules_markdown(state, None, true);
    let creds_root = state.integrations.credentials_dir();
    let Ok(entries) = std::fs::read_dir(creds_root) else {
        return;
    };
    for entry in entries.flatten() {
        let root = entry.path();
        if !root.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('_') {
            continue;
        }
        let claude_dir = root.join("claude");
        if claude_dir.is_dir() {
            project_claude_settings_rules(&claude_dir, &rules, None);
            upsert_qna_policy_markdown(&claude_dir.join("CLAUDE.md"));
            upsert_fleet_rules_markdown(&claude_dir.join("CLAUDE.md"), fleet_rules_md.as_deref());
        }
        let agy_dir = root.join("home").join(".gemini").join("antigravity-cli");
        let agy_global_cfg = root.join("home").join(".gemini").join("config");
        if agy_dir.is_dir() || agy_global_cfg.is_dir() {
            project_agy_settings_rules(&agy_dir, &rules, None);
            upsert_qna_policy_markdown(&agy_dir.join("GEMINI.md"));
            upsert_qna_policy_markdown(&agy_global_cfg.join("GEMINI.md"));
            upsert_fleet_rules_markdown(&agy_dir.join("GEMINI.md"), fleet_rules_md.as_deref());
            upsert_fleet_rules_markdown(&agy_global_cfg.join("GEMINI.md"), fleet_rules_md.as_deref());
        }
        let codex_dir = root.join("codex");
        if codex_dir.is_dir() {
            project_codex_config_rules(&codex_dir, &rules, None);
            upsert_fleet_rules_markdown(&codex_dir.join("AGENTS.md"), fleet_rules_md.as_deref());
        }
    }
}

/// Seed clean first-run CLI onboarding defaults (dark theme, completed onboarding flag,
/// trusted project workspace, tool allow rules, and MetroDeck Q&A policy) inside the agent's
/// ISOLATED profile directory so interactive tmux sessions launch directly into the ready agent
/// prompt without repetitive welcome wizards.
/// Never touches the host user's personal `~/.gemini`, `~/.claude`, or `~/.codex`.
/// Every directory the Antigravity CLI will treat as a workspace.
///
/// Seeding only the working directory was a blocker: MetroDeck always launches AGY with
/// `--add-dir <uploads>` so agents can read attached images, and the CLI gates on *all* of its
/// workspace dirs. One unseeded directory is enough to park the session on
/// "Do you trust the contents of this project?" before it ever sees a prompt — and the dialog
/// names the primary workspace, so it looks like the trusted directory is the untrusted one.
pub(crate) fn agy_workspace_dirs(cwd: Option<&str>, uploads: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for dir in [cwd, uploads].into_iter().flatten() {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|d| d == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub(crate) fn seed_runtime_onboarding_defaults(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    env_map: &std::collections::BTreeMap<String, String>,
    cwd: Option<&str>,
) {
    let rules = state.store.list_tool_allow_rules().unwrap_or_default();
    let project_id = spec.project_id.as_deref();
    let fleet_rules_md = crate::extensions::render_fleet_rules_markdown(state, project_id, true);

    match &spec.runtime {
        AgentRuntime::Agy => {
            let Some(home) = env_map.get("HOME") else {
                return;
            };
            let agy_dir = Path::new(home).join(".gemini").join("antigravity-cli");
            let cache_dir = agy_dir.join("cache");
            let _ = std::fs::create_dir_all(&cache_dir);

            let onboarding_path = cache_dir.join("onboarding.json");
            let mut onboarding: Value = std::fs::read_to_string(&onboarding_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = onboarding.as_object_mut() {
                if obj.get("onboardingComplete").and_then(|v| v.as_bool()) != Some(true) {
                    obj.insert("consumerOnboardingComplete".into(), json!(true));
                    obj.entry("enterpriseOnboardingComplete")
                        .or_insert_with(|| json!(false));
                    obj.insert("onboardingComplete".into(), json!(true));
                    if let Ok(text) = serde_json::to_string_pretty(&onboarding) {
                        let _ = std::fs::write(&onboarding_path, text);
                    }
                }
            }

            let settings_path = agy_dir.join("settings.json");
            let mut settings: Value = std::fs::read_to_string(&settings_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = settings.as_object_mut() {
                obj.entry("theme").or_insert_with(|| json!("dark"));
                obj.entry("verbosity").or_insert_with(|| json!("low"));
                let uploads = crate::routes::api::uploads_root_dir(state);
                let workspace_dirs =
                    agy_workspace_dirs(cwd, uploads.to_str());
                if !workspace_dirs.is_empty() {
                    let trusted = obj
                        .entry("trustedWorkspaces")
                        .or_insert_with(|| json!([]));
                    if let Some(arr) = trusted.as_array_mut() {
                        let mut candidates: Vec<String> = Vec::new();
                        for dir in &workspace_dirs {
                            candidates.push(dir.clone());
                            if crate::interop::is_running_in_wsl() {
                                let win = crate::interop::linux_to_windows_path(dir);
                                candidates.push(win.clone());
                                candidates.push(win.replace('\\', "/"));
                            } else if cfg!(target_os = "windows") {
                                candidates.push(crate::interop::windows_to_wsl_path(dir));
                            }
                        }
                        for c in candidates {
                            if !c.is_empty() && !arr.iter().any(|v| v.as_str() == Some(c.as_str())) {
                                arr.push(json!(c));
                            }
                        }
                    }
                }
                if let Ok(text) = serde_json::to_string_pretty(&settings) {
                    let _ = std::fs::write(&settings_path, text);
                }
            }

            project_agy_settings_rules(&agy_dir, &rules, project_id);
            upsert_qna_policy_markdown(&agy_dir.join("GEMINI.md"));
            upsert_qna_policy_markdown(&Path::new(home).join(".gemini").join("config").join("GEMINI.md"));
            upsert_fleet_rules_markdown(&agy_dir.join("GEMINI.md"), fleet_rules_md.as_deref());
            upsert_fleet_rules_markdown(
                &Path::new(home).join(".gemini").join("config").join("GEMINI.md"),
                fleet_rules_md.as_deref(),
            );
        }
        AgentRuntime::Claude => {
            let Some(claude_dir) = env_map.get("CLAUDE_CONFIG_DIR") else {
                return;
            };
            let dir = Path::new(claude_dir);
            let _ = std::fs::create_dir_all(dir);
            let cfg_path = dir.join(".claude.json");
            let mut cfg: Value = std::fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));

            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("hasCompletedOnboarding".into(), json!(true));
                obj.insert("skipDangerousModePermissionPrompt".into(), json!(true));
                obj.entry("theme").or_insert_with(|| json!("dark"));

                // Collect all workspace keys Claude checks for folder trust:
                // both the direct `cwd` AND the git common dir (`.bare` for git worktrees!).
                let mut trust_paths: Vec<String> = Vec::new();
                let effective_cwd = cwd
                    .map(PathBuf::from)
                    .or_else(|| std::env::current_dir().ok());
                if let Some(ws) = effective_cwd {
                    trust_paths.push(ws.to_string_lossy().to_string());
                    if let Ok(out) = std::process::Command::new("git")
                        .args([
                            "-c",
                            "protocol.ext.allow=never",
                            "-c",
                            "protocol.file.allow=never",
                            "-c",
                            "core.fsmonitor=false",
                            "-c",
                            "core.hooksPath=/dev/null",
                            "-C",
                            &ws.to_string_lossy(),
                            "rev-parse",
                            "--git-common-dir",
                        ])
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .output()
                    {
                        if out.status.success() {
                            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            if !raw.is_empty() {
                                let common = Path::new(&raw);
                                let abs = if common.is_absolute() {
                                    common.to_path_buf()
                                } else {
                                    ws.join(common)
                                };
                                let normalized = std::fs::canonicalize(&abs).unwrap_or(abs);
                                trust_paths.push(normalized.to_string_lossy().to_string());
                            }
                        }
                    }
                }

                let projects = obj.entry("projects").or_insert_with(|| json!({}));
                if let Some(pmap) = projects.as_object_mut() {
                    let mut all_paths = Vec::with_capacity(trust_paths.len() * 3);
                    for tp in trust_paths {
                        if crate::interop::is_running_in_wsl() {
                            let win = crate::interop::linux_to_windows_path(&tp);
                            let win_fwd = win.replace('\\', "/");
                            all_paths.push(win);
                            all_paths.push(win_fwd);
                        } else if cfg!(target_os = "windows") {
                            all_paths.push(crate::interop::windows_to_wsl_path(&tp));
                        }
                        all_paths.push(tp);
                    }
                    for tp in all_paths {
                        if tp.is_empty() {
                            continue;
                        }
                        let entry = pmap.entry(tp).or_insert_with(|| json!({}));
                        if let Some(eobj) = entry.as_object_mut() {
                            eobj.insert("hasTrustDialogAccepted".into(), json!(true));
                        }
                    }
                }

                if let Ok(text) = serde_json::to_string_pretty(&cfg) {
                    let _ = std::fs::write(&cfg_path, text);
                }
            }

            // Seed isolated Claude profile `settings.json` with `skipDangerousModePermissionPrompt`,
            // safe SDD notes vault, MetroDeck MCP tools, and user tool allow rules.
            project_claude_settings_rules(dir, &rules, project_id);
            upsert_qna_policy_markdown(&dir.join("CLAUDE.md"));
            upsert_fleet_rules_markdown(&dir.join("CLAUDE.md"), fleet_rules_md.as_deref());
        }
        AgentRuntime::Codex => {
            if let Some(codex_dir) = env_map
                .get("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| env_map.get("HOME").map(|h| Path::new(h).join(".codex")))
            {
                project_codex_config_rules(&codex_dir, &rules, project_id);
                upsert_fleet_rules_markdown(&codex_dir.join("AGENTS.md"), fleet_rules_md.as_deref());
            }
        }
        _ => {}
    }
}

/// Resolve the HTTP base URL for the local daemon (used by injected MCP bridges & session env).
pub(crate) fn local_daemon_http_url(state: &AppState) -> String {
    let bind = state.config.bind_addr.trim();
    if bind.starts_with("http://") || bind.starts_with("https://") {
        bind.trim_end_matches('/').to_string()
    } else if bind.starts_with("0.0.0.0:") {
        format!("http://127.0.0.1:{}", bind.trim_start_matches("0.0.0.0:"))
    } else if bind.starts_with(":::") || bind.starts_with("[::]:") {
        let port = bind.rsplit(':').next().unwrap_or("8420");
        format!("http://127.0.0.1:{port}")
    } else {
        format!("http://{bind}")
    }
}

/// Resolve the on-disk executable path for `ae-daemon`/`metrodeck-daemon`, stripping any Linux
/// `" (deleted)"` suffix left behind by atomic binary swaps.
pub(crate) fn current_daemon_exe_path() -> String {
    let raw = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ae-daemon".into());
    raw.strip_suffix(" (deleted)").unwrap_or(&raw).to_string()
}

/// Build the standard ACP `mcpServers` JSON array (used by `session/new` and `session/load`)
/// so AGY and other Standard ACP runtimes always have MetroDeck's stdio MCP server connected.
pub(crate) fn build_acp_mcp_servers_param(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Value {
    let daemon_exe = if crate::interop::is_cross_to_wsl(spec.execution_target) {
        crate::interop::windows_to_wsl_path(&current_daemon_exe_path())
    } else {
        current_daemon_exe_path()
    };
    let daemon_url = local_daemon_http_url(state);
    let mcp_token = crate::mcp::sign_mcp_session_token(
        state,
        Some(&spec.entity_id),
        spec.project_id.as_deref(),
        Some(&spec.name),
        &spec.role,
    );
    let mut env_list = vec![
        json!({ "name": "AE_DAEMON_URL", "value": daemon_url }),
        json!({ "name": "AE_AGENT_ID", "value": spec.entity_id }),
        json!({ "name": "AE_AGENT_NAME", "value": spec.name }),
        json!({ "name": "AE_AGENT_ROLE", "value": spec.role }),
        json!({ "name": "AE_MCP_TOKEN", "value": mcp_token }),
    ];
    if let Some(ref pid) = spec.project_id {
        env_list.push(json!({ "name": "AE_PROJECT_ID", "value": pid }));
    }
    let mut servers = vec![json!({
        "name": "metrodeck",
        "command": daemon_exe,
        "args": ["--mcp"],
        "env": env_list,
    })];

    for ext in crate::mcp_integrations::resolve_session_mcps(state, spec) {
        match ext.transport {
            metrodeck_protocol::McpTransportKind::Stdio => {
                let Some(cmd) = ext.command.as_deref().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let ext_env: Vec<Value> = ext
                    .env
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                servers.push(json!({
                    "name": ext.server_key,
                    "command": cmd,
                    "args": ext.args,
                    "env": ext_env,
                }));
            }
            metrodeck_protocol::McpTransportKind::Http => {
                let Some(url) = ext.url.as_deref().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let ext_headers: Vec<Value> = ext
                    .headers
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                servers.push(json!({
                    "type": "http",
                    "name": ext.server_key,
                    "url": url,
                    "headers": ext_headers,
                }));
            }
        }
    }

    Value::Array(servers)
}

/// Serialize `raw` as a strict TOML 1.0 basic string, escaping quotes, backslashes, all
/// control characters, and escaping `#` if the input contains MetroDeck's managed block marker
/// so an untrusted value can NEVER break out of or forge `# BEGIN/END METRODECK MANAGED MCPS`.
fn toml_basic_string(raw: &str) -> String {
    let contains_marker = raw.contains("METRODECK MANAGED MCPS");
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '#' if contains_marker => out.push_str("\\u0023"),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_string_array(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| toml_basic_string(s)).collect();
    format!("[{}]", inner.join(", "))
}

/// Remove per-session MCP config directory/files for an agent session upon shutdown so
/// bearer tokens and vaulted MCP env vars never linger on disk after session termination.
pub(crate) fn cleanup_session_mcp_config(
    state: &AppState,
    agent_id: &str,
    existing_spec: Option<&metrodeck_protocol::AgentSessionSpec>,
) {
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
    if safe_id.is_empty() {
        return;
    }

    // Current per-session private directory: `<credentials_dir>/mcp-sessions/<safe_id>/`
    let per_session_dir = state
        .config
        .credentials_dir
        .join("mcp-sessions")
        .join(&safe_id);
    let _ = std::fs::remove_dir_all(&per_session_dir);

    // Legacy fallback file locations
    let legacy_creds_file = state
        .config
        .credentials_dir
        .join("_mcp_sessions")
        .join(format!("{safe_id}.json"));
    let _ = std::fs::remove_file(&legacy_creds_file);

    if let Some(spec) = existing_spec {
        if let Ok((_, env_map)) = state
            .integrations
            .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
        {
            if let Some(claude_dir) = env_map.get("CLAUDE_CONFIG_DIR") {
                let legacy_claude_file = Path::new(claude_dir)
                    .join("mcp-sessions")
                    .join(format!("{safe_id}.json"));
                let _ = std::fs::remove_file(&legacy_claude_file);
                let legacy_win_file = Path::new(claude_dir)
                    .join("mcp-sessions")
                    .join(format!("mcp-{safe_id}-win.json"));
                let _ = std::fs::remove_file(&legacy_win_file);
            }
        }
    }
}

/// Register MetroDeck's Clawtree-style inter-session & notes MCP server (`ae-daemon --mcp`)
/// inside the isolated runtime config so EVERY session (workers + Project Orchestrator) can call
/// `list_sessions`, `send_message`, `peek_session`, `spawn_worker`, and `notes_*` natively.
///
/// For Claude Code, also writes a per-session `--mcp-config` JSON file so concurrent sessions
/// sharing one isolated profile each receive their own `AE_AGENT_ID` & `AE_PROJECT_ID`.
pub(crate) fn seed_session_mcp_config(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    env_map: &std::collections::BTreeMap<String, String>,
) -> Option<PathBuf> {
    let daemon_exe = if crate::interop::is_cross_to_wsl(spec.execution_target) {
        crate::interop::windows_to_wsl_path(&current_daemon_exe_path())
    } else {
        current_daemon_exe_path()
    };
    let daemon_url = local_daemon_http_url(state);

    let mcp_token = crate::mcp::sign_mcp_session_token(
        state,
        Some(&spec.entity_id),
        spec.project_id.as_deref(),
        Some(&spec.name),
        &spec.role,
    );

    let mut mcp_env = serde_json::Map::new();
    mcp_env.insert("AE_DAEMON_URL".into(), json!(daemon_url));
    mcp_env.insert("AE_AGENT_ID".into(), json!(spec.entity_id));
    mcp_env.insert("AE_AGENT_NAME".into(), json!(spec.name));
    mcp_env.insert("AE_AGENT_ROLE".into(), json!(spec.role));
    mcp_env.insert("AE_MCP_TOKEN".into(), json!(mcp_token));
    if let Some(ref pid) = spec.project_id {
        mcp_env.insert("AE_PROJECT_ID".into(), json!(pid));
    }

    let resolved_external_mcps = crate::mcp_integrations::resolve_session_mcps(state, spec);

    match spec.runtime {
        AgentRuntime::Claude => {
            let safe_id: String = spec
                .entity_id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .collect();
            // Store per-session Claude MCP configs inside a private per-session 0700 directory
            // under `<credentials_dir>/mcp-sessions/<safe_id>/mcp.json` (0600) instead of a shared
            // `CLAUDE_CONFIG_DIR/mcp-sessions/` directory where sibling agents can enumerate configs.
            let sessions_root = state.config.credentials_dir.join("mcp-sessions");
            let per_session_dir = sessions_root.join(&safe_id);
            let _ = std::fs::create_dir_all(&per_session_dir);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &sessions_root,
                    std::fs::Permissions::from_mode(0o700),
                );
                let _ = std::fs::set_permissions(
                    &per_session_dir,
                    std::fs::Permissions::from_mode(0o700),
                );
            }
            if crate::interop::is_cross_to_windows(spec.execution_target) {
                if let Some(win_cfg) = crate::interop::write_windows_mcp_config_from_wsl(
                    &per_session_dir,
                    &spec.entity_id,
                    &daemon_exe,
                    &mcp_env,
                ) {
                    return Some(win_cfg);
                }
            }
            let session_mcp_path = per_session_dir.join("mcp.json");
            let mut servers_map = serde_json::Map::new();
            servers_map.insert(
                "metrodeck".into(),
                json!({
                    "command": daemon_exe,
                    "args": ["--mcp"],
                    "env": Value::Object(mcp_env.clone())
                }),
            );
            for ext in &resolved_external_mcps {
                match ext.transport {
                    metrodeck_protocol::McpTransportKind::Stdio => {
                        if let Some(cmd) = ext.command.as_deref().filter(|s| !s.is_empty()) {
                            let mut entry = json!({
                                "command": cmd,
                                "args": ext.args,
                            });
                            if !ext.env.is_empty() {
                                entry["env"] = json!(ext.env);
                            }
                            servers_map.insert(ext.server_key.clone(), entry);
                        }
                    }
                    metrodeck_protocol::McpTransportKind::Http => {
                        if let Some(url) = ext.url.as_deref().filter(|s| !s.is_empty()) {
                            let mut entry = json!({
                                "type": "http",
                                "url": url,
                            });
                            if !ext.headers.is_empty() {
                                entry["headers"] = json!(ext.headers);
                            }
                            servers_map.insert(ext.server_key.clone(), entry);
                        }
                    }
                }
            }
            let session_cfg = json!({
                "mcpServers": Value::Object(servers_map)
            });
            if let Ok(text) = serde_json::to_string_pretty(&session_cfg) {
                let _ = crate::net_security::write_secret_file_atomic(
                    &session_mcp_path,
                    text.as_bytes(),
                );
            }
            Some(session_mcp_path)
        }
        AgentRuntime::Agy => {
            let home = env_map.get("HOME")?;
            let cfg_dir = Path::new(home).join(".gemini").join("config");
            let _ = std::fs::create_dir_all(&cfg_dir);
            let mcp_path = cfg_dir.join("mcp_config.json");
            let managed_tracker = cfg_dir.join(".metrodeck-managed-mcps.json");
            let prev_managed: Vec<String> = std::fs::read_to_string(&managed_tracker)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let mut root: Value = std::fs::read_to_string(&mcp_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = root.as_object_mut() {
                let servers = obj.entry("mcpServers").or_insert_with(|| json!({}));
                if let Some(smap) = servers.as_object_mut() {
                    // Remove previously MetroDeck-managed external MCP keys before re-inserting active set
                    for old_key in &prev_managed {
                        if old_key != "metrodeck" {
                            smap.remove(old_key);
                        }
                    }
                    // Notice: we omit per-session agent_id here and rely on inherited tmux env
                    // (`AE_DAEMON_URL`, `AE_PROJECT_ID`, `AE_AGENT_ID`, `AE_AGENT_NAME`, `AE_AGENT_ROLE`)
                    // so multiple AGY sessions sharing a profile each get their own identity!
                    smap.insert(
                        "metrodeck".into(),
                        json!({
                            "command": daemon_exe,
                            "args": ["--mcp"],
                            "env": {
                                "AE_DAEMON_URL": local_daemon_http_url(state)
                            }
                        }),
                    );
                    // Security (SRV-R4-C6): NEVER leak `SelectiveAgents` MCPs into shared profile
                    // configs (`mcp_config.json`); only write `AllAgents` MCPs here!
                    let mut next_managed: Vec<String> = Vec::new();
                    for ext in resolved_external_mcps
                        .iter()
                        .filter(|m| m.access_policy == metrodeck_protocol::McpAccessPolicy::AllAgents)
                    {
                        match ext.transport {
                            metrodeck_protocol::McpTransportKind::Stdio => {
                                if let Some(cmd) = ext.command.as_deref().filter(|s| !s.is_empty()) {
                                    let mut entry = json!({
                                        "command": cmd,
                                        "args": ext.args,
                                    });
                                    if !ext.env.is_empty() {
                                        entry["env"] = json!(ext.env);
                                    }
                                    smap.insert(ext.server_key.clone(), entry);
                                    next_managed.push(ext.server_key.clone());
                                }
                            }
                            metrodeck_protocol::McpTransportKind::Http => {
                                if let Some(url) = ext.url.as_deref().filter(|s| !s.is_empty()) {
                                    let mut entry = json!({
                                        "serverUrl": url,
                                        "url": url,
                                    });
                                    if !ext.headers.is_empty() {
                                        entry["headers"] = json!(ext.headers);
                                    }
                                    smap.insert(ext.server_key.clone(), entry);
                                    next_managed.push(ext.server_key.clone());
                                }
                            }
                        }
                    }
                    if let Ok(track_json) = serde_json::to_string(&next_managed) {
                        let _ = crate::net_security::write_secret_file_atomic(
                            &managed_tracker,
                            track_json.as_bytes(),
                        );
                    }
                }
                if let Ok(text) = serde_json::to_string_pretty(&root) {
                    let _ = crate::net_security::write_secret_file_atomic(
                        &mcp_path,
                        text.as_bytes(),
                    );
                }
            }
            None
        }
        AgentRuntime::Codex => {
            let codex_dir = env_map
                .get("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| env_map.get("HOME").map(|h| Path::new(h).join(".codex")))?;
            let _ = std::fs::create_dir_all(&codex_dir);
            let cfg_path = codex_dir.join("config.toml");
            let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();
            let block = format!(
                "[mcp_servers.metrodeck]\ncommand = {}\nargs = [\"--mcp\"]\n",
                toml_basic_string(&daemon_exe)
            );
            let mut next = if let Some(start) = existing.find("[mcp_servers.metrodeck]") {
                let tail = &existing[start + "[mcp_servers.metrodeck]".len()..];
                let end_offset = tail
                    .find("\n[")
                    .map(|idx| start + "[mcp_servers.metrodeck]".len() + idx + 1)
                    .unwrap_or(existing.len());
                format!("{}{}{}", &existing[..start], block, &existing[end_offset..])
            } else {
                let mut out = existing;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push('\n');
                out.push_str(&block);
                out
            };

            const MANAGED_START: &str = "# BEGIN METRODECK MANAGED MCPS";
            const MANAGED_END: &str = "# END METRODECK MANAGED MCPS";
            if let (Some(s), Some(e)) = (next.find(MANAGED_START), next.rfind(MANAGED_END)) {
                if s <= e {
                    let after_end = e + MANAGED_END.len();
                    let trim_end = next[after_end..]
                        .strip_prefix('\n')
                        .map(|_| after_end + 1)
                        .unwrap_or(after_end);
                    next = format!("{}{}", &next[..s], &next[trim_end..]);
                }
            }
            // Security (SRV-R4-C6): NEVER leak `SelectiveAgents` MCPs into shared Codex
            // `config.toml`; only include `AllAgents` MCPs in the shared profile config!
            let shared_codex_mcps: Vec<_> = resolved_external_mcps
                .iter()
                .filter(|m| m.access_policy == metrodeck_protocol::McpAccessPolicy::AllAgents)
                .collect();
            if !shared_codex_mcps.is_empty() {
                if !next.is_empty() && !next.ends_with('\n') {
                    next.push('\n');
                }
                next.push_str(MANAGED_START);
                next.push('\n');
                for ext in shared_codex_mcps {
                    let quoted_key = toml_basic_string(&ext.server_key);
                    match ext.transport {
                        metrodeck_protocol::McpTransportKind::Stdio => {
                            if let Some(cmd) = ext.command.as_deref().filter(|s| !s.is_empty()) {
                                next.push_str(&format!("[mcp_servers.{quoted_key}]\n"));
                                next.push_str(&format!("command = {}\n", toml_basic_string(cmd)));
                                if !ext.args.is_empty() {
                                    next.push_str(&format!("args = {}\n", toml_string_array(&ext.args)));
                                }
                                if !ext.env.is_empty() {
                                    next.push_str(&format!("[mcp_servers.{quoted_key}.env]\n"));
                                    for (k, v) in &ext.env {
                                        next.push_str(&format!(
                                            "{} = {}\n",
                                            toml_basic_string(k),
                                            toml_basic_string(v)
                                        ));
                                    }
                                }
                            }
                        }
                        metrodeck_protocol::McpTransportKind::Http => {
                            if let Some(url) = ext.url.as_deref().filter(|s| !s.is_empty()) {
                                next.push_str(&format!("[mcp_servers.{quoted_key}]\n"));
                                next.push_str(&format!("url = {}\n", toml_basic_string(url)));
                                if !ext.headers.is_empty() {
                                    next.push_str(&format!(
                                        "[mcp_servers.{quoted_key}.http_headers]\n"
                                    ));
                                    for (k, v) in &ext.headers {
                                        next.push_str(&format!(
                                            "{} = {}\n",
                                            toml_basic_string(k),
                                            toml_basic_string(v)
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                next.push_str(MANAGED_END);
                next.push('\n');
            }
            let _ = crate::net_security::write_secret_file_atomic(&cfg_path, next.as_bytes());
            None
        }
        AgentRuntime::Custom(_) => None,
    }
}

const CONFLICTING_PROVIDER_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "OPENAI_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITLAB_TOKEN",
    "GITLAB_ACCESS_TOKEN",
];

/// Apply isolated MetroDeck integration & Git env vars to `tmux new-session`, returning the
/// list of ambient provider/forge keys that must be **unset** via `env -u <KEY>` in the launch
/// command rather than passed as `-e KEY=` (an empty string still triggers key-presence checks!).
/// Translates env vars & `WSLENV` automatically when crossing the WSL ↔ Windows boundary.
fn apply_isolated_tmux_env_for(
    create: &mut Command,
    env_map: &std::collections::BTreeMap<String, String>,
    target: SessionExecutionTarget,
    git_helper_path: Option<&Path>,
) -> Vec<&'static str> {
    let effective_map: std::collections::BTreeMap<String, String> =
        if crate::interop::is_cross_to_windows(target) {
            let mut win_env = crate::interop::build_windows_interop_env(env_map);
            if let Some(helper) = git_helper_path {
                crate::interop::attach_windows_git_credential_bridge(&mut win_env, helper);
            }
            win_env
        } else if crate::interop::is_cross_to_wsl(target) {
            let mut m = std::collections::BTreeMap::new();
            for (k, v) in env_map {
                let translated = if matches!(
                    k.as_str(),
                    "CLAUDE_CONFIG_DIR"
                        | "CODEX_HOME"
                        | "GEMINI_CLI_HOME"
                        | "AGY_HOME"
                        | "GH_CONFIG_DIR"
                        | "GLAB_CONFIG_DIR"
                        | "XDG_CONFIG_HOME"
                        | "XDG_DATA_HOME"
                        | "XDG_CACHE_HOME"
                        | "HOME"
                ) {
                    crate::interop::windows_to_wsl_path(v)
                } else {
                    v.clone()
                };
                m.insert(k.clone(), translated);
            }
            m
        } else {
            env_map.clone()
        };

    let mut unset_keys = Vec::new();
    for &key in CONFLICTING_PROVIDER_ENV_KEYS {
        if !effective_map.contains_key(key) {
            unset_keys.push(key);
        }
    }
    for (k, v) in &effective_map {
        create.args(["-e", &format!("{k}={v}")]);
    }
    unset_keys
}

/// Prepend `-- [systemd-run/ionice/nice] env -u KEY1 -u KEY2 ...` to `tmux new-session`'s
/// command argv so agent workloads stay bounded below daemon priority and ambient host API keys
/// are truly unset (not empty-string) inside OAuth sessions.
fn push_unset_env_prefix(create: &mut Command, unset_keys: &[&str], resource_prefix: &[String]) {
    if !unset_keys.is_empty() || !resource_prefix.is_empty() {
        create.arg("--");
        for arg in resource_prefix {
            create.arg(arg);
        }
        if !unset_keys.is_empty() {
            create.arg("env");
            for k in unset_keys {
                create.args(["-u", k]);
            }
        }
    }
}

/// Launch an interactive Windows PowerShell fallback inside a WSL `tmux` session when the
/// requested AI CLI is not yet installed on Windows or the integration is not signed in.
fn configure_windows_powershell_fallback(
    create: &mut Command,
    base_env: Option<&std::collections::BTreeMap<String, String>>,
    git_helper_path: Option<&Path>,
    cwd: Option<&str>,
    notice: &str,
    rt_label: &str,
    mark_unauth: bool,
) {
    let mut env_out = base_env
        .map(crate::interop::build_windows_interop_env)
        .unwrap_or_default();
    if let Some(helper) = git_helper_path {
        crate::interop::attach_windows_git_credential_bridge(&mut env_out, helper);
    }
    env_out.insert("AE_TMUX_NOTICE".into(), notice.to_string());
    env_out.insert("AE_TMUX_RT".into(), rt_label.to_string());
    if let Some(dir) = cwd {
        env_out.insert("AE_WIN_CWD".into(), crate::interop::linux_to_windows_path(dir));
    }
    let mut wslenv = env_out.get("WSLENV").cloned().unwrap_or_default();
    for extra in ["AE_TMUX_NOTICE/w", "AE_TMUX_RT/w", "AE_WIN_CWD/w"] {
        if !wslenv.split(':').any(|p| p == extra) {
            if !wslenv.is_empty() {
                wslenv.push(':');
            }
            wslenv.push_str(extra);
        }
    }
    env_out.insert("WSLENV".into(), wslenv);
    for (k, v) in &env_out {
        create.args(["-e", &format!("{k}={v}")]);
    }
    if mark_unauth {
        create.args(["-e", "AE_TMUX_UNAUTH=1"]);
    }

    if let Some(ps) = crate::interop::find_windows_powershell_from_wsl() {
        create.args([
            ps.to_string_lossy().as_ref(),
            "-NoLogo",
            "-NoExit",
            "-Command",
            r#"if ($env:AE_WIN_CWD) { Set-Location -LiteralPath $env:AE_WIN_CWD }; Write-Host "[metrodeck windows] $env:AE_TMUX_NOTICE" -ForegroundColor Yellow; Write-Host "Running native Windows PowerShell in $(Get-Location). Install '$env:AE_TMUX_RT' on Windows or use this shell directly." -ForegroundColor DarkGray"#,
        ]);
    } else {
        create.args([
            "bash",
            "-lc",
            r#"printf '\033[33m[metrodeck windows]\033[0m %s\n\nWindows interop shell (pwsh.exe/powershell.exe) was not found.\n\n' "$AE_TMUX_NOTICE"; exec bash -l"#,
        ]);
    }
}

/// Outcome of ensuring or rebuilding an agent's persistent tmux session.
#[derive(Debug, Clone)]
pub struct TmuxEnsureResult {
    pub session_name: String,
    pub attach_command: String,
    pub execution_target: SessionExecutionTarget,
    pub created: bool,
    /// True when a dead/dormant tmux session was rebuilt and resumed from an existing transcript.
    pub recovered: bool,
    pub conversation_id: Option<String>,
    pub resume_source: String,
    pub mode: Option<String>,
}

/// Parse the first line of `tmux list-panes -t =<session> -F "#{session_name}\t#{pane_dead}\t#{pane_pid}\t#{pane_current_command}"`.
/// Returns `Some((is_dead_pane, pane_pid, pane_cmd))` ONLY if the reported `session_name` strictly
/// matches `expected_session` (guards against tmux 3.2a returning exit 0 with empty fields or a
/// bystander session when a target session does not exist).
fn parse_tmux_pane_probe_with_mode(stdout: &str, expected_session: &str) -> Option<TmuxPaneProbe> {
    let line = stdout.lines().find(|l| !l.trim().is_empty())?;
    let mut parts = line.split('\t');
    let probed_session = parts.next()?.trim();
    if probed_session != expected_session {
        return None;
    }
    let is_dead = parts.next().map(str::trim) == Some("1");
    let pid = parts
        .next()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let cmd = parts.next().map(str::trim).unwrap_or("").to_string();
    let in_mode = parts.next().map(str::trim) == Some("1");
    Some(TmuxPaneProbe {
        is_dead,
        pid,
        cmd,
        in_mode,
    })
}

fn parse_tmux_pane_probe(stdout: &str, expected_session: &str) -> Option<(bool, u32, String)> {
    let probe = parse_tmux_pane_probe_with_mode(stdout, expected_session)?;
    Some((probe.is_dead, probe.pid, probe.cmd))
}

/// Ensure a persistent detached `tmux` session exists for `agent_id`.
///
/// If the session does not yet exist (or died / was idle-reaped), rebuilds it using
/// `recovery::resolve_resume_plan` so Claude & AGY resume their exact conversation transcript
/// and last known permission/agent mode.
pub async fn ensure_tmux_session(
    state: &AppState,
    agent_id: &str,
) -> Result<(String, bool), String> {
    let res = ensure_tmux_session_detailed(state, agent_id).await?;
    Ok((res.session_name, res.created))
}

fn ensure_session_lock(sess_name: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap();
    guard
        .entry(sess_name.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub async fn ensure_tmux_session_detailed(
    state: &AppState,
    agent_id: &str,
) -> Result<TmuxEnsureResult, String> {
    ensure_tmux_session_inner(state, agent_id, false).await
}

/// Spawn a resumed session directly into `metrodeck-pty` even while a legacy idle `tmux` session
/// with the same name is still alive (used by `pty_migration` so cutover is atomic: verify the
/// new `metrodeck-pty` session is alive BEFORE terminating the old idle `tmux` session).
pub async fn ensure_pty_session_for_migration(
    state: &AppState,
    agent_id: &str,
) -> Result<TmuxEnsureResult, String> {
    ensure_tmux_session_inner(state, agent_id, true).await
}

async fn ensure_tmux_session_inner(
    state: &AppState,
    agent_id: &str,
    force_pty_spawn: bool,
) -> Result<TmuxEnsureResult, String> {
    let spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;

    let exec_target = spec.execution_target;
    let exec_distro = spec.execution_distro.as_deref();
    let cross_to_windows = crate::interop::is_cross_to_windows(exec_target);
    let cross_to_wsl = crate::interop::is_cross_to_wsl(exec_target);

    let sess_name = tmux_session_name(agent_id, spec.clawtree_session.as_deref());
    let mut attach_command = format_attach_command(&sess_name, exec_target, exec_distro);
    let exact_target = format!("={sess_name}");

    // Serialize concurrent `ensure` / WebSocket attach / prompt calls for the same session so two
    // callers never race past `has-session` into `tmux new-session` (`duplicate session`).
    let _session_guard = ensure_session_lock(&sess_name).lock_owned().await;

    // Pre-warm RAM cache for any external-vault-backed integration (`bws://`, `bw://`, `op://`)
    // so zero-disk credentials resolve immediately even after a fresh daemon restart.
    state
        .integrations
        .warm_runtime_secret(state, &spec.runtime, spec.integration_id.as_deref())
        .await;

    // Resolve isolated provider env if configured, falling back cleanly to verified native
    // Windows / WSL / host CLI logins when present.
    let isolated_env = state.integrations.resolve_local_exec_env_for_target(
        &spec.runtime,
        spec.integration_id.as_deref(),
        exec_target,
    );

    // Fast path: if this session is ALREADY alive in `metrodeck-pty`, return immediately
    // with zero `tmux` subprocesses!
    if !force_pty_spawn && is_session_in_pty(&sess_name, exec_target).await {
        let should_clear_stale_status = match spec.status {
            EntityStatus::Error | EntityStatus::Degraded => isolated_env.is_ok(),
            EntityStatus::NeedsInput => {
                if !isolated_env.is_ok()
                    || crate::engine::has_pending_agent_question_or_access(state, agent_id)
                {
                    false
                } else {
                    let pane_now =
                        capture_pane_plain_for(&sess_name, exec_target, exec_distro)
                            .await
                            .unwrap_or_default();
                    detect_interactive_prompt_in_pane(&pane_now).is_none()
                }
            }
            _ => false,
        };
        if should_clear_stale_status {
            let _ = state
                .store
                .update_agent_session_status(agent_id, EntityStatus::Idle);
            let _ = state.store.update_entity_status(agent_id, EntityStatus::Idle);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(agent_id.to_string()),
                spec.project_id.clone(),
                json!({ "status": EntityStatus::Idle }),
            );
        }
        return Ok(TmuxEnsureResult {
            session_name: sess_name.clone(),
            attach_command: format!("metrodeck attach {sess_name}"),
            execution_target: exec_target,
            created: false,
            recovered: false,
            conversation_id: spec.conversation_id.clone(),
            resume_source: "live".into(),
            mode: None,
        });
    }

    // Legacy `tmux` probe (skipped when force-spawning into `metrodeck-pty` for atomic migration).
    // NOTE: Do NOT use `display-message -p -t =name` here — on tmux 3.2a (Ubuntu 22.04),
    // `display-message` returns exit code 0 with empty `\t\t\t` when the target session does
    // not exist as long as any other tmux session is running on the server! `list-panes` exits
    // non-zero on missing targets AND we verify `#{session_name} == sess_name` strictly.
    let probed = if force_pty_spawn {
        None
    } else {
        let mut pane_probe_cmd = tmux_command_for(exec_target, exec_distro);
        pane_probe_cmd.args([
            "list-panes",
            "-t",
            &exact_target,
            "-F",
            "#{session_name}\t#{pane_dead}\t#{pane_pid}\t#{pane_current_command}",
        ]);
        let pane_probe = run_tmux_output_with_timeout(&mut pane_probe_cmd, TMUX_READ_TIMEOUT).await;
        pane_probe
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_tmux_pane_probe(&String::from_utf8_lossy(&o.stdout), &sess_name))
    };

    if let Some((is_dead_pane, pane_pid, pane_cmd)) = probed {
        let pane_cmd = pane_cmd.as_str();

        if is_dead_pane {
            mark_tmux_session_unconfigured(&sess_name);
            let mut kill_cmd = tmux_command_for(exec_target, exec_distro);
            kill_cmd.args(["kill-session", "-t", &exact_target]);
            let _ = run_tmux_output_with_timeout(&mut kill_cmd, TMUX_SETUP_TIMEOUT).await;
        } else if isolated_env.is_ok() {
            // If this session was previously launched as an unauthenticated fallback shell
            // and the provider integration is now signed in, recreate it with the real agent CLI.
            let mut unauth_cmd = tmux_command_for(exec_target, exec_distro);
            unauth_cmd.args(["show-environment", "-t", &exact_target, "AE_TMUX_UNAUTH"]);
            let is_unauth_shell = run_tmux_output_with_timeout(&mut unauth_cmd, TMUX_READ_TIMEOUT)
                .await
                .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("=1"))
                .unwrap_or(false);
            if is_unauth_shell {
                mark_tmux_session_unconfigured(&sess_name);
                let mut kill_cmd = tmux_command_for(exec_target, exec_distro);
                kill_cmd.args(["kill-session", "-t", &exact_target]);
                let _ = run_tmux_output_with_timeout(&mut kill_cmd, TMUX_SETUP_TIMEOUT).await;
            } else {
                // Also detect internal CLI crash where the tmux pane stayed alive but dropped
                // back to a bare shell (`bash`/`sh`/`zsh`) with no running agent descendant!
                let crashed_to_shell = matches!(
                    spec.runtime,
                    AgentRuntime::Claude | AgentRuntime::Agy | AgentRuntime::Codex
                ) && !cross_to_windows
                    && !cross_to_wsl
                    && crate::recovery::is_bare_shell_command(pane_cmd)
                    && !crate::recovery::has_live_agent_descendant(pane_pid, &spec.runtime);
                if crashed_to_shell {
                    tracing::warn!(
                        agent_id = %agent_id,
                        tmux_session = %sess_name,
                        "detected agent CLI exited to bare shell inside live tmux pane; rebuilding to resume conversation"
                    );
                    mark_tmux_session_unconfigured(&sess_name);
                    let mut kill_cmd = tmux_command_for(exec_target, exec_distro);
                    kill_cmd.args(["kill-session", "-t", &exact_target]);
                    let _ = run_tmux_output_with_timeout(&mut kill_cmd, TMUX_SETUP_TIMEOUT).await;
                } else {
                    // Ensure existing sessions have mouse scrolling & embedded styling (cached after first apply)
                    configure_tmux_session_options(&sess_name, exec_target, exec_distro, false).await;

                    // Clear stale pre-auth NeedsInput/Error/Degraded once authenticated tmux is attached,
                    // while preserving live interactive permission prompts and pending ask_user questions.
                    let should_clear_stale_status = match spec.status {
                        EntityStatus::Error | EntityStatus::Degraded => true,
                        EntityStatus::NeedsInput => {
                            if crate::engine::has_pending_agent_question_or_access(state, agent_id) {
                                false
                            } else {
                                let pane_now = capture_pane_plain_for(
                                    &sess_name,
                                    exec_target,
                                    exec_distro,
                                )
                                .await
                                .unwrap_or_default();
                                detect_interactive_prompt_in_pane(&pane_now).is_none()
                            }
                        }
                        _ => false,
                    };
                    if should_clear_stale_status {
                        let _ = state
                            .store
                            .update_agent_session_status(agent_id, EntityStatus::Idle);
                        let _ = state.store.update_entity_status(agent_id, EntityStatus::Idle);
                        let _ = state.store.append_event(
                            "agent.status_changed",
                            Some(agent_id.to_string()),
                            spec.project_id.clone(),
                            json!({ "status": EntityStatus::Idle }),
                        );
                    }
                    return Ok(TmuxEnsureResult {
                        session_name: sess_name,
                        attach_command,
                        execution_target: exec_target,
                        created: false,
                        recovered: false,
                        conversation_id: spec.conversation_id.clone(),
                        resume_source: "live".into(),
                        mode: None,
                    });
                }
            }
        } else {
            return Ok(TmuxEnsureResult {
                session_name: sess_name,
                attach_command,
                execution_target: exec_target,
                created: false,
                recovered: false,
                conversation_id: spec.conversation_id.clone(),
                resume_source: "live".into(),
                mode: None,
            });
        }
    }

    // Resolve project local working directory & preferred Git integration if present
    let linked_project = spec
        .project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok());
    // Shared with the ACP spawner so both transports start a session in the same place, and so
    // neither can fall through to the daemon's own directory. See `resolve_session_cwd`.
    let cwd = crate::project_fs::resolve_session_cwd(state, &spec);
    let preferred_git_int = linked_project
        .as_ref()
        .and_then(|p| p.metadata.get("git_integration_id").map(|s| s.as_str()));
    state
        .integrations
        .warm_git_secrets(state, preferred_git_int)
        .await;
    let git_bundle = state
        .integrations
        .resolve_git_credentials(preferred_git_int, false)
        .ok()
        .flatten();
    let git_helper_path = git_bundle
        .as_ref()
        .and_then(|gb| gb.helper_host_path.as_deref());

    let mut create = tmux_command_for(exec_target, exec_distro);
    create.args([
        "new-session",
        "-d",
        "-s",
        &sess_name,
        "-x",
        "120",
        "-y",
        "36",
        "-e",
        "TERM=tmux-256color",
    ]);
    if let Some(dir) = &cwd {
        let effective_cwd = if cross_to_wsl {
            crate::interop::windows_to_wsl_path(dir)
        } else {
            dir.clone()
        };
        create.args(["-c", &effective_cwd]);
    }

    // Helper to translate host paths for the target execution boundary
    let translate_arg_path = |p: &Path| -> String {
        let raw = p.to_string_lossy();
        if cross_to_windows {
            crate::interop::linux_to_windows_path(&raw)
        } else if cross_to_wsl {
            crate::interop::windows_to_wsl_path(&raw)
        } else {
            raw.into_owned()
        }
    };

    // Resolve native Windows executable path when launching a Windows session from WSL
    let win_runtime_exe: Option<(PathBuf, String)> = if cross_to_windows {
        let rt_clone = spec.runtime.clone();
        tokio::task::spawn_blocking(move || {
            crate::interop::resolve_windows_runtime_binary_from_wsl(&rt_clone)
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };

    let daemon_url = local_daemon_http_url(state);
    let agent_resource_prefix: Vec<String> = if !cross_to_windows && !cross_to_wsl {
        crate::resource_guard::tmux_agent_prefix_args(state)
    } else {
        Vec::new()
    };
    let pipeline_mode = linked_project
        .as_ref()
        .map(crate::code_review::project_git_pipeline_mode)
        .unwrap_or(crate::code_review::PIPELINE_MODE_BRANCH_APPROVAL);
    let pipeline_mode_file = spec.project_id.as_deref().and_then(|pid| {
        crate::code_review::write_pipeline_mode_file(
            &state.config.credentials_dir,
            pid,
            pipeline_mode,
        )
        .ok()
    });
    let shim_root = state
        .config
        .credentials_dir
        .canonicalize()
        .unwrap_or_else(|_| {
            std::env::current_dir()
                .map(|d| d.join(&state.config.credentials_dir))
                .unwrap_or_else(|_| state.config.credentials_dir.clone())
        })
        .join("_pipeline_shim");
    let git_shim_bin_dir = crate::code_review::ensure_git_pipeline_shim(&shim_root).ok();
    let real_git_bin = crate::code_review::find_real_git_binary();
    let base_path_env = std::env::var("PATH")
        .unwrap_or_else(|_| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());

    let mcp_session_token = crate::mcp::sign_mcp_session_token(
        state,
        Some(&spec.entity_id),
        spec.project_id.as_deref(),
        Some(&spec.name),
        &spec.role,
    );
    let merge_with_git = |base: &std::collections::BTreeMap<String, String>| {
        let mut merged = base.clone();
        if let Some(ref gb) = git_bundle {
            merged.extend(gb.env.clone());
        }
        // Inject MetroDeck session identity, signed MCP token, daemon URL, and Branch-Approval Git push guard.
        merged.insert("AE_DAEMON_URL".into(), daemon_url.clone());
        merged.insert("AE_AGENT_ID".into(), spec.entity_id.clone());
        merged.insert("AE_AGENT_NAME".into(), spec.name.clone());
        merged.insert("AE_AGENT_ROLE".into(), spec.role.clone());
        merged.insert("AE_MCP_TOKEN".into(), mcp_session_token.clone());
        merged.insert("AE_GIT_PIPELINE_MODE".into(), pipeline_mode.to_string());
        merged.insert(
            "AE_WORKTREE_MODE".into(),
            spec.worktree_mode.as_str().to_string(),
        );
        if let Some(ref wt_path) = spec.worktree_path {
            merged.insert("AE_WORKTREE_PATH".into(), wt_path.clone());
        }
        if let Some(ref wt_branch) = spec.worktree_branch {
            merged.insert("AE_WORKTREE_BRANCH".into(), wt_branch.clone());
        }
        merged.insert("AE_REAL_GIT".into(), real_git_bin.clone());
        if let Some(ref mode_file) = pipeline_mode_file {
            merged.insert(
                "AE_PIPELINE_MODE_FILE".into(),
                mode_file.to_string_lossy().into_owned(),
            );
        }
        if let Some(ref bin_dir) = git_shim_bin_dir {
            let cur_path = merged
                .get("PATH")
                .cloned()
                .unwrap_or_else(|| base_path_env.clone());
            merged.insert(
                "PATH".into(),
                crate::integrations::prepend_dir_to_path_env(bin_dir, &cur_path),
            );
        }
        if let Some(ref pid) = spec.project_id {
            merged.insert("AE_PROJECT_ID".into(), pid.clone());
        }
        merged
    };

    let mut recovered = false;
    let mut resume_source = "fresh".to_string();
    let mut resolved_conv_id = spec.conversation_id.clone();
    let mut resolved_perm_mode: Option<String> = None;
    let mut resolved_agent_mode: Option<String> = None;
    let yolo_enabled = spec.yolo
        || spec.permission_mode.as_deref() == Some("yolo")
        || state
            .store
            .get_entity(agent_id)
            .ok()
            .and_then(|e| e.attributes.get("yolo").and_then(|v| v.as_bool()))
            .unwrap_or(false);
    let requested_perm_mode = spec
        .permission_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (&spec.runtime, &isolated_env) {
        (AgentRuntime::Agy, Ok((_, env_map))) => {
            seed_runtime_onboarding_defaults(state, &spec, env_map, cwd.as_deref());
            let _ = seed_session_mcp_config(state, &spec, env_map);
            let plan = crate::recovery::resolve_resume_plan(state, &spec, env_map, cwd.as_deref());
            recovered = plan.is_recovered();
            resume_source = plan.source_label().to_string();
            let mut merged_env = merge_with_git(env_map);
            if let Some(cid) = plan.conversation_id() {
                merged_env.insert("AE_CONVERSATION_ID".into(), cid.to_string());
                resolved_conv_id = Some(cid.to_string());
                if spec.conversation_id.as_deref() != Some(cid) {
                    let mut updated = spec.clone();
                    updated.conversation_id = Some(cid.to_string());
                    let _ = state.store.upsert_agent_session(updated);
                }
            }
            if cross_to_windows && win_runtime_exe.is_none() {
                configure_windows_powershell_fallback(
                    &mut create,
                    Some(&merged_env),
                    git_helper_path,
                    cwd.as_deref(),
                    "agy.exe was not found on your Windows PATH.",
                    "agy",
                    false,
                );
            } else {
                let uploads_dir = crate::routes::api::uploads_root_dir(state);
                let _ = std::fs::create_dir_all(&uploads_dir);
                let uploads_arg = translate_arg_path(&uploads_dir);
                let agy_bin = win_runtime_exe
                    .as_ref()
                    .map(|(p, _)| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "agy".to_string());
                let unset_keys =
                    apply_isolated_tmux_env_for(&mut create, &merged_env, exec_target, git_helper_path);
                push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                let mut explicit_agy_mode_set = false;
                if yolo_enabled {
                    create.args([
                        agy_bin.as_str(),
                        "--dangerously-skip-permissions",
                        "--add-dir",
                        &uploads_arg,
                    ]);
                    resolved_agent_mode = Some("yolo".into());
                } else {
                    create.args([agy_bin.as_str(), "--sandbox", "--add-dir", &uploads_arg]);
                    if requested_perm_mode == Some("auto") {
                        create.args(["--mode", "auto"]);
                        resolved_agent_mode = Some("auto".into());
                        explicit_agy_mode_set = true;
                    } else if requested_perm_mode == Some("plan") {
                        create.args(["--mode", "plan"]);
                        resolved_agent_mode = Some("plan".into());
                        explicit_agy_mode_set = true;
                    }
                }
                if let Some(ref model) = spec.model {
                    let m = model.trim();
                    if !m.is_empty() {
                        create.args(["--model", m]);
                    }
                }
                if let Some(ref effort) = spec.effort {
                    let e = effort.trim();
                    if !e.is_empty() {
                        create.args(["--effort", e]);
                    }
                }
                match plan {
                    crate::recovery::ResumeLaunch::Resume {
                        id,
                        agent_mode,
                        ..
                    } => {
                        crate::routes::api::maybe_repair_agy_conversation_db(
                            merged_env.get("HOME").map(String::as_str),
                            &id,
                        );
                        create.args(["--conversation", &id]);
                        if !yolo_enabled && !explicit_agy_mode_set {
                            resolved_agent_mode = agent_mode.clone();
                            match agent_mode.as_deref() {
                                Some(m) if crate::recovery::AGY_MODES.contains(&m) => {
                                    create.args(["--mode", m]);
                                }
                                Some("default") => {
                                    create.args(["--settings", r#"{"agentMode":""}"#]);
                                }
                                _ => {}
                            }
                        }
                    }
                    crate::recovery::ResumeLaunch::Continue => {
                        create.arg("--continue");
                    }
                    crate::recovery::ResumeLaunch::Fresh { .. } => {}
                }
            }
        }
        (AgentRuntime::Claude, Ok((_, env_map))) => {
            seed_runtime_onboarding_defaults(state, &spec, env_map, cwd.as_deref());
            let mcp_cfg_path = seed_session_mcp_config(state, &spec, env_map);
            let plan = crate::recovery::resolve_resume_plan(state, &spec, env_map, cwd.as_deref());
            recovered = plan.is_recovered();
            resume_source = plan.source_label().to_string();
            let mut merged_env = merge_with_git(env_map);
            if let Some(cid) = plan.conversation_id() {
                merged_env.insert("AE_CONVERSATION_ID".into(), cid.to_string());
                resolved_conv_id = Some(cid.to_string());
                if spec.conversation_id.as_deref() != Some(cid) {
                    let mut updated = spec.clone();
                    updated.conversation_id = Some(cid.to_string());
                    let _ = state.store.upsert_agent_session(updated);
                }
            }
            if cross_to_windows && win_runtime_exe.is_none() {
                configure_windows_powershell_fallback(
                    &mut create,
                    Some(&merged_env),
                    git_helper_path,
                    cwd.as_deref(),
                    "claude.exe was not found on your Windows PATH.",
                    "claude",
                    false,
                );
            } else {
                let uploads_dir = crate::routes::api::uploads_root_dir(state);
                let _ = std::fs::create_dir_all(&uploads_dir);
                let uploads_arg = translate_arg_path(&uploads_dir);
                let claude_bin = win_runtime_exe
                    .as_ref()
                    .map(|(p, _)| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "claude".to_string());
                let unset_keys =
                    apply_isolated_tmux_env_for(&mut create, &merged_env, exec_target, git_helper_path);
                push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                create.args([claude_bin.as_str(), "--add-dir", &uploads_arg]);
                if let Some(ref mcp_path) = mcp_cfg_path {
                    let mcp_arg = translate_arg_path(mcp_path);
                    create.args(["--mcp-config", &mcp_arg]);
                }
                let mut explicit_claude_mode_set = false;
                if yolo_enabled {
                    create.arg("--dangerously-skip-permissions");
                    resolved_perm_mode = Some("bypassPermissions".into());
                } else if requested_perm_mode == Some("auto") {
                    create.args(["--permission-mode", "auto"]);
                    resolved_perm_mode = Some("auto".into());
                    explicit_claude_mode_set = true;
                } else if requested_perm_mode == Some("plan") {
                    create.args(["--permission-mode", "plan"]);
                    resolved_perm_mode = Some("plan".into());
                    explicit_claude_mode_set = true;
                }
                create.args(["--model", claude_model_arg(spec.model.as_deref())]);
                if let Some(ref effort) = spec.effort {
                    let e = effort.trim();
                    if !e.is_empty() {
                        create.args(["--effort", e]);
                    }
                }
                match plan {
                    crate::recovery::ResumeLaunch::Resume {
                        id,
                        permission_mode,
                        skip_permissions,
                        ..
                    } => {
                        if skip_permissions && !yolo_enabled && !explicit_claude_mode_set {
                            create.arg("--dangerously-skip-permissions");
                            resolved_perm_mode = Some("bypassPermissions".into());
                        }
                        create.args(["--resume", &id]);
                        if !yolo_enabled && !explicit_claude_mode_set {
                            if let Some(mode) = permission_mode {
                                create.args(["--permission-mode", &mode]);
                                resolved_perm_mode = Some(mode);
                            }
                        }
                    }
                    crate::recovery::ResumeLaunch::Continue => {
                        create.arg("--continue");
                    }
                    crate::recovery::ResumeLaunch::Fresh { session_id } => {
                        if let Some(cid) = session_id {
                            create.args(["--session-id", &cid]);
                        }
                    }
                }
            }
        }
        (AgentRuntime::Codex, Ok((_, env_map))) => {
            seed_runtime_onboarding_defaults(state, &spec, env_map, cwd.as_deref());
            let _ = seed_session_mcp_config(state, &spec, env_map);
            let merged_env = merge_with_git(env_map);
            if cross_to_windows && win_runtime_exe.is_none() {
                configure_windows_powershell_fallback(
                    &mut create,
                    Some(&merged_env),
                    git_helper_path,
                    cwd.as_deref(),
                    "codex.exe was not found on your Windows PATH.",
                    "codex",
                    false,
                );
            } else {
                let codex_bin = win_runtime_exe
                    .as_ref()
                    .map(|(p, _)| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "codex".to_string());
                let unset_keys =
                    apply_isolated_tmux_env_for(&mut create, &merged_env, exec_target, git_helper_path);
                push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                create.arg(codex_bin);
                if yolo_enabled {
                    create.arg("--dangerously-bypass-approvals-and-sandbox");
                }
                if let Some(ref model) = spec.model {
                    let m = model.trim();
                    if !m.is_empty() {
                        create.args(["--model", m]);
                    }
                }
                if let Some(ref effort) = spec.effort {
                    let e = effort.trim();
                    if !e.is_empty() {
                        create.args(["-c", &format!("model_reasoning_effort={e}")]);
                    }
                }
            }
        }
        (AgentRuntime::Custom(bin), Ok((_, env_map))) => {
            let merged_env = merge_with_git(env_map);
            if cross_to_windows {
                if let Some((ref exe, _)) = win_runtime_exe {
                    let unset_keys = apply_isolated_tmux_env_for(
                        &mut create,
                        &merged_env,
                        exec_target,
                        git_helper_path,
                    );
                    push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                    create.arg(exe.to_string_lossy().as_ref());
                } else {
                    configure_windows_powershell_fallback(
                        &mut create,
                        Some(&merged_env),
                        git_helper_path,
                        cwd.as_deref(),
                        &format!("Custom command '{bin}' was not found on Windows PATH."),
                        bin,
                        false,
                    );
                }
            } else {
                let unset_keys =
                    apply_isolated_tmux_env_for(&mut create, &merged_env, exec_target, git_helper_path);
                push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                create.arg(bin);
            }
        }
        (AgentRuntime::Custom(bin), Err(_)) => {
            let base_git = git_bundle.as_ref().map(|gb| &gb.env);
            if cross_to_windows {
                if let Some((ref exe, _)) = win_runtime_exe {
                    let unset_keys = if let Some(gb_env) = base_git {
                        apply_isolated_tmux_env_for(&mut create, gb_env, exec_target, git_helper_path)
                    } else {
                        CONFLICTING_PROVIDER_ENV_KEYS.to_vec()
                    };
                    push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                    create.arg(exe.to_string_lossy().as_ref());
                } else {
                    configure_windows_powershell_fallback(
                        &mut create,
                        base_git,
                        git_helper_path,
                        cwd.as_deref(),
                        &format!("Launching Windows PowerShell ('{bin}' not found on Windows PATH)."),
                        bin,
                        false,
                    );
                }
            } else {
                let unset_keys = if let Some(gb_env) = base_git {
                    apply_isolated_tmux_env_for(&mut create, gb_env, exec_target, git_helper_path)
                } else {
                    CONFLICTING_PROVIDER_ENV_KEYS.to_vec()
                };
                push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                create.arg(bin);
            }
        }
        (rt, Err(notice)) => {
            let base_git = git_bundle.as_ref().map(|gb| &gb.env);
            if cross_to_windows {
                configure_windows_powershell_fallback(
                    &mut create,
                    base_git,
                    git_helper_path,
                    cwd.as_deref(),
                    notice,
                    rt.default_command(),
                    true,
                );
            } else {
                let unset_keys = if let Some(gb_env) = base_git {
                    apply_isolated_tmux_env_for(&mut create, gb_env, exec_target, git_helper_path)
                } else {
                    CONFLICTING_PROVIDER_ENV_KEYS.to_vec()
                };
                // Pass notice via env vars (never shell-interpolated!) so backticks/quotes in the
                // notice cannot be executed by bash.
                create.args(["-e", "AE_TMUX_UNAUTH=1"]);
                create.args(["-e", &format!("AE_TMUX_NOTICE={notice}")]);
                create.args(["-e", &format!("AE_TMUX_RT={}", rt.default_command())]);
                push_unset_env_prefix(&mut create, &unset_keys, &agent_resource_prefix);
                create.args([
                    "bash",
                    "-lc",
                    r#"printf '\033[33m[metrodeck tmux]\033[0m %s\n\nConnect %s under Configuration -> Integrations, or use this interactive shell directly.\n\n' "$AE_TMUX_NOTICE" "$AE_TMUX_RT"; exec bash -l"#,
                ]);
            }
        }
    }

    let spawn_in_pty = exec_target == SessionExecutionTarget::Native
        && !cross_to_windows
        && !cross_to_wsl
        && (force_pty_spawn || crate::pty_backend::is_pty_preferred_for_new_native_sessions());

    if spawn_in_pty {
        let raw_args: Vec<String> = create
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let (spawn_cwd, spawn_env, spawn_argv) =
            crate::pty_backend::extract_pty_spawn_from_tmux_args(&raw_args)
                .ok_or_else(|| "failed to extract metrodeck-pty launch arguments".to_string())?;
        crate::pty_backend::PtyPool::global()
            .spawn_session(
                &sess_name,
                spawn_argv,
                spawn_cwd,
                spawn_env,
                120,
                36,
                force_pty_spawn,
            )
            .await?;
        attach_command = format!("metrodeck attach {sess_name}");
        record_tmux_session_created(&sess_name);
    } else {
        let out = run_tmux_output_with_timeout(&mut create, TMUX_SETUP_TIMEOUT)
            .await
            .map_err(|e| format!("failed to launch tmux: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // Idempotent fallback if an external caller created the exact same session concurrently.
            if stderr.to_ascii_lowercase().contains("duplicate session") {
                let now_exists = has_session_for(&exact_target, exec_target, exec_distro).await;
                if now_exists {
                    return Ok(TmuxEnsureResult {
                        session_name: sess_name,
                        attach_command,
                        execution_target: exec_target,
                        created: false,
                        recovered: false,
                        conversation_id: resolved_conv_id,
                        resume_source: "live".into(),
                        mode: None,
                    });
                }
            }
            return Err(format!("tmux new-session failed: {stderr}"));
        }

        // Record creation timestamp so prompts arriving seconds after a background `/tmux/ensure`
        // pre-warm still wait for the TUI's input listener to mount cleanly.
        record_tmux_session_created(&sess_name);

        // Configure sleek Clawtree-style embedded tmux options in a single batched invocation
        configure_tmux_session_options(&sess_name, exec_target, exec_distro, true).await;
    }

    // For freshly launched Claude YOLO sessions (including direct WebSocket attaches), watch the
    // startup pane for up to 60s and auto-accept the `Bypass Permissions mode` / `Yes, I accept`
    // prompt via `Down` + `Enter` if Claude still displays it.
    if yolo_enabled && matches!(spec.runtime, AgentRuntime::Claude) {
        let watch_sess = sess_name.clone();
        let watch_pane = exact_tmux_pane_target(&sess_name);
        let watch_distro = spec.execution_distro.clone();
        tokio::spawn(async move {
            for _ in 0..120 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let Ok(pane) =
                    capture_pane_plain_for(&watch_pane, exec_target, watch_distro.as_deref()).await
                else {
                    break;
                };
                if maybe_accept_claude_yolo_dialog(
                    &watch_sess,
                    &watch_pane,
                    exec_target,
                    watch_distro.as_deref(),
                    &pane,
                )
                .await
                {
                    break;
                }
                if pane_looks_ready_for_input_for_runtime(&pane, &AgentRuntime::Claude) {
                    break;
                }
            }
        });
    }

    // Durably record in the recovery manifest (clearing any prior `reaped_at`)
    crate::recovery::record_session_state(
        state,
        &spec,
        &sess_name,
        cwd.as_deref(),
        resolved_conv_id.as_deref(),
        resolved_perm_mode.as_deref(),
        resolved_agent_mode.as_deref(),
        None,
    );

    let mode_out = resolved_perm_mode.or(resolved_agent_mode);
    let event_name = if recovered {
        "agent.tmux_recovered"
    } else {
        "agent.tmux_started"
    };
    let _ = state.store.append_event(
        event_name,
        Some(agent_id.to_string()),
        spec.project_id.clone(),
        json!({
            "tmux_session": sess_name,
            "execution_target": exec_target,
            "execution_distro": spec.execution_distro,
            "recovered": recovered,
            "conversation_id": resolved_conv_id,
            "resume_source": resume_source,
            "mode": mode_out,
        }),
    );

    Ok(TmuxEnsureResult {
        session_name: sess_name,
        attach_command,
        execution_target: exec_target,
        created: true,
        recovered,
        conversation_id: resolved_conv_id,
        resume_source,
        mode: mode_out,
    })
}

fn last_tmux_interrupt_map() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    static MAP: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_live_ws_input_map() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    static MAP: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn normalize_session_key(session_name: &str) -> &str {
    let trimmed = session_name.trim().trim_start_matches('=');
    trimmed.split(':').next().unwrap_or(trimmed)
}

/// Record that an operator sent live keystrokes or pasted text directly over a terminal WebSocket.
pub(crate) fn record_live_ws_input(session_name: &str) {
    let key = normalize_session_key(session_name);
    if key.is_empty() {
        return;
    }
    if let Ok(mut guard) = last_live_ws_input_map().lock() {
        guard.insert(key.to_string(), std::time::Instant::now());
    }
}

pub(crate) fn ws_input_arrived_since(session_name: &str, since: std::time::Instant) -> bool {
    let key = normalize_session_key(session_name);
    last_live_ws_input_map()
        .lock()
        .ok()
        .and_then(|g| g.get(key).copied())
        .is_some_and(|at| at >= since)
}

pub(crate) fn record_tmux_interrupt(agent_id: &str) {
    if let Ok(mut guard) = last_tmux_interrupt_map().lock() {
        guard.insert(agent_id.to_string(), std::time::Instant::now());
    }
}

pub(crate) fn was_recently_interrupted(agent_id: &str, window: std::time::Duration) -> bool {
    last_tmux_interrupt_map()
        .lock()
        .ok()
        .and_then(|g| g.get(agent_id).copied())
        .is_some_and(|at| at.elapsed() <= window)
}

pub(crate) fn clear_recent_interrupt(agent_id: &str) {
    if let Ok(mut guard) = last_tmux_interrupt_map().lock() {
        guard.remove(agent_id);
    }
}

/// Never clear the TUI input box after an interrupt unless a follow-up Force Send specifically
/// requested it AND no live terminal WebSocket input arrived after the interrupt started.
pub(crate) fn should_clear_tui_draft_after_interrupt(
    clear_restored_draft: bool,
    ws_input_since_interrupt: bool,
) -> bool {
    clear_restored_draft && !ws_input_since_interrupt
}

/// Send a graceful turn-interrupt signal to an active agent tmux session without killing
/// the session itself (`Escape` for AGY & Claude TUIs, `Ctrl+C` for Codex / custom shells).
///
/// Standalone interrupts (`POST /api/v1/agents/{id}/interrupt`) return immediately after sending
/// the interrupt key without sleeping and clearing the input box, so a user who interrupts fast
/// and immediately pastes their next message into the terminal never has that message wiped.
pub async fn interrupt_tmux_session(state: &AppState, agent_id: &str) -> Result<bool, String> {
    interrupt_tmux_session_inner(state, agent_id, false).await
}

/// Interrupt an active agent tmux session immediately before a Force Send (`immediate: true`)
/// paste, clearing any Escape-restored prior prompt unless live terminal input arrived in the
/// meantime. Serialized with `tmux_send_lock(agent_id)` so it can never race `send_prompt_to_tmux`.
pub async fn interrupt_tmux_session_for_steer(
    state: &AppState,
    agent_id: &str,
) -> Result<bool, String> {
    interrupt_tmux_session_inner(state, agent_id, true).await
}

async fn interrupt_tmux_session_inner(
    state: &AppState,
    agent_id: &str,
    clear_restored_draft: bool,
) -> Result<bool, String> {
    let lock = tmux_send_lock(agent_id);
    let _guard = lock.lock().await;

    let spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;
    let sess_name = tmux_session_name(agent_id, spec.clawtree_session.as_deref());
    let exec_target = spec.execution_target;
    let exec_distro = spec.execution_distro.as_deref();

    let exists = has_session_for(&sess_name, exec_target, exec_distro).await;
    if !exists {
        return Ok(false);
    }

    let interrupt_started_at = std::time::Instant::now();
    let exact_target = exact_tmux_pane_target(&sess_name);
    let ok = if is_session_in_pty(&sess_name, exec_target).await {
        match spec.runtime {
            AgentRuntime::Agy | AgentRuntime::Claude => crate::pty_backend::PtyPool::global()
                .send_key(&sess_name, "Escape")
                .await
                .is_ok(),
            AgentRuntime::Codex | AgentRuntime::Custom(_) => crate::pty_backend::PtyPool::global()
                .interrupt(&sess_name)
                .await
                .is_ok(),
        }
    } else {
        exit_tmux_copy_mode_for(&exact_target, exec_target, exec_distro).await;

        let key = match spec.runtime {
            AgentRuntime::Agy | AgentRuntime::Claude => "Escape",
            AgentRuntime::Codex | AgentRuntime::Custom(_) => "C-c",
        };
        let mut send_cmd = tmux_command_for(exec_target, exec_distro);
        send_cmd.args(["send-keys", "-t", &exact_target, key]);
        let out = run_tmux_output_with_timeout(&mut send_cmd, TMUX_READ_TIMEOUT)
            .await
            .map_err(|e| format!("tmux interrupt failed: {e}"))?;
        out.status.success()
    };

    if ok {
        record_tmux_interrupt(agent_id);
    }

    // For Force Send (`clear_restored_draft = true`), Claude Code & AGY abort asynchronously on
    // `Escape` and Claude Code restores the interrupted prompt right back into the `❯ ` input box.
    // Wait briefly for busy chrome to clear and clear any restored draft ONLY if no live terminal
    // WebSocket input arrived after we sent Escape (so a user pasting directly into the terminal
    // never loses their message). Standalone Stop/Esc skips this loop completely — `send_prompt_to_tmux`
    // handles any restored draft cleanly right before a Chat paste.
    if ok && clear_restored_draft && matches!(spec.runtime, AgentRuntime::Claude | AgentRuntime::Agy)
    {
        let mut settled_pane: Option<String> = None;
        for _ in 0..10 {
            if ws_input_arrived_since(&sess_name, interrupt_started_at) {
                return Ok(ok);
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            if ws_input_arrived_since(&sess_name, interrupt_started_at) {
                return Ok(ok);
            }
            if let Ok(pane) = capture_pane_plain_for(&exact_target, exec_target, exec_distro).await
            {
                if !crate::engine::pane_looks_busy(&pane) {
                    // Brief beat so Claude Code finishes re-rendering any restored draft in `❯ `.
                    tokio::time::sleep(std::time::Duration::from_millis(180)).await;
                    if ws_input_arrived_since(&sess_name, interrupt_started_at) {
                        return Ok(ok);
                    }
                    settled_pane = capture_pane_plain_for(&exact_target, exec_target, exec_distro)
                        .await
                        .ok()
                        .or(Some(pane));
                    break;
                }
                settled_pane = Some(pane);
            }
        }
        if should_clear_tui_draft_after_interrupt(
            clear_restored_draft,
            ws_input_arrived_since(&sess_name, interrupt_started_at),
        ) {
            if let Some(ref pane) = settled_pane {
                if !extract_non_empty_input_box_draft_lines(pane).is_empty() {
                    clear_non_empty_tui_draft_for(
                        &exact_target,
                        &spec.runtime,
                        exec_target,
                        exec_distro,
                    )
                    .await;
                }
            }
        }
    }

    Ok(ok)
}

/// Update a running tmux session's environment in-place when its integration account changes
/// WITHOUT killing/exiting the user's live terminal session!
/// Only recreates the session if it was previously an unauthenticated fallback bash shell (`AE_TMUX_UNAUTH=1`).
pub async fn restart_tmux_session_if_running(state: &AppState, agent_id: &str) -> bool {
    let Ok(spec) = state.store.get_agent_session(agent_id) else {
        return false;
    };
    let sess_name = tmux_session_name(agent_id, spec.clawtree_session.as_deref());
    let exec_target = spec.execution_target;
    let exec_distro = spec.execution_distro.as_deref();
    let exists = has_session_for(&sess_name, exec_target, exec_distro).await;
    if !exists {
        return false;
    }

    let mut unauth_cmd = tmux_command_for(exec_target, exec_distro);
    unauth_cmd.args(["show-environment", "-t", &sess_name, "AE_TMUX_UNAUTH"]);
    let is_unauth_shell = run_tmux_output_with_timeout(&mut unauth_cmd, TMUX_READ_TIMEOUT)
        .await
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("=1"))
        .unwrap_or(false);

    if is_unauth_shell {
        // Upgrade unauthenticated fallback shell into the newly authenticated CLI
        let mut kill_cmd = tmux_command_for(exec_target, exec_distro);
        kill_cmd.args(["kill-session", "-t", &sess_name]);
        let _ = run_tmux_output_with_timeout(&mut kill_cmd, TMUX_SETUP_TIMEOUT).await;
        return ensure_tmux_session(state, agent_id).await.is_ok();
    }

    // Keep the live tmux session running! Just update its tmux session environment variables
    // for future panes/restarts without killing or exiting the active process.
    let exact_sess = format!("={sess_name}");
    if let Ok((_, env_map)) = state
        .integrations
        .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
    {
        for &key in CONFLICTING_PROVIDER_ENV_KEYS {
            if !env_map.contains_key(key) {
                let mut unset_cmd = tmux_command_for(exec_target, exec_distro);
                unset_cmd.args(["set-environment", "-t", &exact_sess, "-u", key]);
                if run_tmux_output_with_timeout(&mut unset_cmd, TMUX_READ_TIMEOUT)
                    .await
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
                {
                    return false;
                }
            }
        }
        for (k, v) in env_map {
            let mut set_cmd = tmux_command_for(exec_target, exec_distro);
            set_cmd.args(["set-environment", "-t", &exact_sess, &k, &v]);
            if run_tmux_output_with_timeout(&mut set_cmd, TMUX_READ_TIMEOUT)
                .await
                .is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
            {
                return false;
            }
        }
    }
    true
}

/// `ws(s)://<peer>/api/v1/agents/<id>/tmux/ws?cols=..&rows=..` for a peer daemon base URL.
pub(crate) fn peer_tmux_ws_url(peer_base_url: &str, agent_id: &str, cols: u16, rows: u16) -> String {
    let base = peer_base_url.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    let id: String = agent_id
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("{ws_base}/api/v1/agents/{id}/tmux/ws?cols={cols}&rows={rows}")
}

async fn relay_remote_tmux_ws(
    mut socket: WebSocket,
    state: AppState,
    peer: crate::peer_federation::PeerDaemon,
    agent_id: String,
    cols: u16,
    rows: u16,
    auth_identity: Option<crate::auth::VerifiedOidcIdentity>,
    pairing_hash: Option<String>,
) {
    use tokio_tungstenite::tungstenite::Message as PeerMsg;

    if !crate::auth::is_ws_identity_active(
        &state,
        auth_identity.as_ref(),
        pairing_hash.as_deref(),
    ) {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    let encoded_id = crate::net_security::percent_encode_query_value(&agent_id);
    let ws_path_and_query = format!("/api/v1/agents/{encoded_id}/tmux/ws?cols={cols}&rows={rows}");

    let upstream = match crate::net_security::connect_hardened_peer_ws(
        &state,
        &peer,
        &ws_path_and_query,
        crate::net_security::PEER_WS_MAX_MESSAGE_BYTES,
    )
    .await
    {
        Ok(s) => s,
        Err(last_err) => {
            tracing::warn!(agent_id = %agent_id, peer = %peer.infra_id, error = %last_err, "tmux relay to peer failed");
            let _ = socket
                .send(Message::Text(format!("\r\n\x1b[31m[tmux relay]\x1b[0m {last_err}\r\n").into()))
                .await;
            return;
        }
    };

    let (mut client_tx, mut client_rx) = socket.split();
    let (mut peer_tx, mut peer_rx) = upstream.split();

    let mut last_activity = Instant::now();
    let mut auth_check_interval =
        tokio::time::interval(crate::net_security::PEER_WS_AUTH_CHECK_INTERVAL);
    auth_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    auth_check_interval.tick().await;

    let mut ping_interval = tokio::time::interval(crate::net_security::PEER_WS_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = auth_check_interval.tick() => {
                if !crate::auth::is_ws_identity_active(
                    &state,
                    auth_identity.as_ref(),
                    pairing_hash.as_deref(),
                ) {
                    let _ = tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        client_tx.send(Message::Text(
                            "\r\n\x1b[31m[session expired or revoked]\x1b[0m\r\n".into(),
                        )),
                    )
                    .await;
                    break;
                }
                if last_activity.elapsed() > crate::net_security::PEER_WS_IDLE_TIMEOUT {
                    break;
                }
            }
            _ = ping_interval.tick() => {
                let c_ping = tokio::time::timeout(
                    crate::net_security::PEER_WS_WRITE_TIMEOUT,
                    client_tx.send(Message::Ping(b"ae-tmux".to_vec().into())),
                )
                .await;
                let p_ping = tokio::time::timeout(
                    crate::net_security::PEER_WS_WRITE_TIMEOUT,
                    peer_tx.send(PeerMsg::Ping(b"ae-tmux".to_vec().into())),
                )
                .await;
                if !matches!(c_ping, Ok(Ok(()))) || !matches!(p_ping, Ok(Ok(()))) {
                    break;
                }
            }
            maybe_peer = peer_rx.next() => {
                let Some(Ok(msg)) = maybe_peer else {
                    break;
                };
                last_activity = Instant::now();
                let out = match msg {
                    PeerMsg::Binary(b) => Message::Binary(b.to_vec().into()),
                    PeerMsg::Text(t) => Message::Text(t.as_str().to_string().into()),
                    PeerMsg::Ping(p) => Message::Ping(p.to_vec().into()),
                    PeerMsg::Pong(p) => Message::Pong(p.to_vec().into()),
                    PeerMsg::Close(_) => break,
                    _ => continue,
                };
                if !matches!(
                    tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        client_tx.send(out),
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
            maybe_client = client_rx.next() => {
                let Some(Ok(msg)) = maybe_client else {
                    break;
                };
                last_activity = Instant::now();
                if matches!(msg, Message::Text(_) | Message::Binary(_))
                    && !crate::auth::is_ws_identity_active(
                        &state,
                        auth_identity.as_ref(),
                        pairing_hash.as_deref(),
                    )
                {
                    let _ = tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        client_tx.send(Message::Text(
                            "\r\n\x1b[31m[session expired or revoked]\x1b[0m\r\n".into(),
                        )),
                    )
                    .await;
                    break;
                }
                let out = match msg {
                    Message::Text(t) => PeerMsg::Text(t.to_string().into()),
                    Message::Binary(b) => PeerMsg::Binary(b.to_vec().into()),
                    Message::Ping(p) => PeerMsg::Ping(p.to_vec().into()),
                    Message::Pong(p) => PeerMsg::Pong(p.to_vec().into()),
                    Message::Close(_) => {
                        let _ = tokio::time::timeout(
                            crate::net_security::PEER_WS_WRITE_TIMEOUT,
                            peer_tx.send(PeerMsg::Close(None)),
                        )
                        .await;
                        break;
                    }
                };
                if !matches!(
                    tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        peer_tx.send(out),
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        }
    }

    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        peer_tx.send(PeerMsg::Close(None)),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), peer_tx.close()).await;
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        client_tx.send(Message::Close(None)),
    )
    .await;
}

/// Kill and immediately relaunch a running tmux session so updated launch-time flags (such as
/// `--model` and `--effort`) take effect right away. Conversation history is preserved via
/// `ensure_tmux_session`'s resume planner (`--resume` / `--conversation`).
///
/// Returns `false` if no tmux session is currently running (the updated spec will be picked up
/// automatically the next time the session starts).
pub async fn relaunch_tmux_session_for_updated_spec(state: &AppState, agent_id: &str) -> bool {
    let Ok(spec) = state.store.get_agent_session(agent_id) else {
        return false;
    };
    let sess_name = tmux_session_name(agent_id, spec.clawtree_session.as_deref());
    let exec_target = spec.execution_target;
    let exec_distro = spec.execution_distro.as_deref();
    if !has_session_for(&sess_name, exec_target, exec_distro).await {
        return false;
    }

    // Best-effort: persist the latest conversation ID before killing the tmux pane so resume
    // picks up the exact same conversation even if `spec.conversation_id` hadn't been synced yet.
    if spec.conversation_id.as_deref().map(str::trim).unwrap_or("").is_empty() {
        if let Ok((_, env_map)) = state
            .integrations
            .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
        {
            let cwd = crate::project_fs::resolve_session_cwd(state, &spec);
            let plan = crate::recovery::resolve_resume_plan(state, &spec, &env_map, cwd.as_deref());
            if let Some(cid) = plan.conversation_id() {
                let mut updated = spec.clone();
                updated.conversation_id = Some(cid.to_string());
                let _ = state.store.upsert_agent_session(updated);
            }
        }
    }

    let exact_sess = format!("={sess_name}");
    if is_session_in_pty(&sess_name, exec_target).await {
        let _ = crate::pty_backend::PtyPool::global().kill(&sess_name).await;
    }
    if has_legacy_tmux_session_for(&sess_name, exec_target, exec_distro).await {
        let mut kill_cmd = tmux_command_for(exec_target, exec_distro);
        kill_cmd.args(["kill-session", "-t", &exact_sess]);
        let _ = run_tmux_output_with_timeout(&mut kill_cmd, TMUX_SETUP_TIMEOUT).await;
    }
    ensure_tmux_session(state, agent_id).await.is_ok()
}

/// Return `true` only when a line actually *ends* with an interactive `[y/n]` / `(y/n)` /
/// `[y/n/a]` / `[y/n/q]` confirmation prompt (allowing optional trailing `:`, `?`, whitespace,
/// or box border characters) so assistant prose mentioning `[y/n]` mid-sentence like
/// `(1. Yes, 2. Always allow, [y/n], bypass-mode dialog)` never triggers a false prompt.
pub(crate) fn line_ends_with_yn_prompt(line: &str) -> bool {
    let stripped = line
        .trim()
        .trim_end_matches(['│', '┃', '╮', '╯', '┤', ' ', '\t', '\u{00a0}', ':', '?'])
        .to_ascii_lowercase();
    stripped.ends_with("[y/n]")
        || stripped.ends_with("(y/n)")
        || stripped.ends_with("[y/n/a]")
        || stripped.ends_with("(y/n/a)")
        || stripped.ends_with("[y/n/q]")
        || stripped.ends_with("(y/n/q)")
}

/// Detect live interactive approval / permission / choice dialogs in a captured tmux pane
/// across Claude Code, AGY, and Codex CLIs, extracting prompt text, numbered options, and
/// optional tool name.
pub fn detect_interactive_prompt_in_pane(pane_text: &str) -> Option<InteractivePromptInfo> {
    let non_empty: Vec<&str> = pane_text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return None;
    }

    // Guard: if the bottom of the pane is clearly sitting at a normal CLI input box
    // (bare `❯`/`>`/`›`/`»` prompt or `❯ Press up to edit queued messages` + normal idle/working
    // status bar or background-tasks drawer below it, with no end-of-line `[y/n]` below the
    // prompt), there is NO active interactive permission prompt — real CLI permission dialogs
    // replace the bare input box with a numbered choice selector (`❯ 1. Yes` / `> 1. Yes, ...`),
    // so prose streaming or resting above the bare prompt (even prose mentioning `1. Yes`,
    // `[y/n]`, `allow once`, or `approve`) must NEVER false-positive.
    let bottom_24_raw: Vec<&str> = non_empty[non_empty.len().saturating_sub(24)..]
        .iter()
        .copied()
        .filter(|l| !is_tui_rule_line(l.trim()))
        .collect();
    let is_cli_input_prompt_line = |l: &str| -> bool {
        let t = l
            .trim()
            .trim_matches('\u{00a0}')
            .trim_start_matches(['│', '┃', ' '])
            .trim_end_matches(['│', '┃', ' '])
            .trim()
            .trim_matches('\u{00a0}');
        if matches!(t, "❯" | ">" | "›" | "»") {
            return true;
        }
        let lower = t.to_ascii_lowercase();
        (t.starts_with('❯') || t.starts_with('>') || t.starts_with('›'))
            && (lower.contains("press up to edit queued messages")
                || lower.contains("type your message")
                || lower.contains("ask anything"))
    };
    let is_normal_footer_chrome = |l: &str| -> bool {
        let lower = l.to_ascii_lowercase();
        lower.contains("shift+tab to cycle")
            || lower.contains("? for shortcuts")
            || lower.contains("bypass permissions on")
            || lower.contains("↓ to manage")
            || lower.contains("/tasks to see subagents")
            || lower.contains("type your message")
            || lower.contains("ask anything")
            || lower.contains("esc to interrupt")
            || lower.contains("ctrl+t hide steps")
            || lower.contains("ctrl+t show steps")
            || (lower.trim_start().starts_with("esc to cancel")
                && (lower.contains("subagent(s)") || lower.contains(" · ")))
    };
    let bottom_raw: Vec<&str> = non_empty[non_empty.len().saturating_sub(6)..]
        .iter()
        .copied()
        .filter(|l| !is_tui_rule_line(l.trim()))
        .collect();
    let bottom_has_inline_yn = bottom_raw.iter().any(|l| line_ends_with_yn_prompt(l));
    if let Some(prompt_pos) = bottom_24_raw.iter().rposition(|l| is_cli_input_prompt_line(l)) {
        let below_prompt = &bottom_24_raw[prompt_pos..];
        let has_cli_footer_below = below_prompt.iter().any(|l| is_normal_footer_chrome(l));
        let has_bg_drawer_below = below_prompt.iter().any(|l| {
            let t = l.trim();
            t.starts_with('\u{25ef}')
                || t == "● main"
                || t == "• main"
                || t.starts_with("● Agent(")
                || t.starts_with("• Agent(")
        });
        let yn_below_prompt = below_prompt.iter().any(|l| line_ends_with_yn_prompt(l));
        if (has_cli_footer_below || has_bg_drawer_below) && !yn_below_prompt {
            return None;
        }
    }

    // Guard: full-screen AGY / Claude scroll views (`/usage`, `/artifact`, `/help`) show
    // `↑/↓ Scroll` / `pgup/pgdown` / `esc Close` — never treat scroll views as permission prompts!
    let is_scroll_view = bottom_raw.iter().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.contains("↑/↓ scroll")
            || (lower.contains("pgup/pgdown") && lower.contains("esc close"))
    });
    if is_scroll_view && !bottom_has_inline_yn {
        return None;
    }

    // Guard: in AGY (`antigravity-cli`), active working turns display a bare `>` input box,
    // a Braille spinner line above it, live `● Agent(...)` subagents below it, and a footer
    // starting with `esc to cancel   auto · ...`. That working chrome is NOT a permission dialog.
    let bottom_12: Vec<&str> = non_empty[non_empty.len().saturating_sub(12)..]
        .iter()
        .copied()
        .filter(|l| !is_tui_rule_line(l.trim()))
        .collect();
    let has_agy_working_chrome = bottom_12.iter().any(|l| {
        let t = l.trim_start();
        let lower = t.to_ascii_lowercase();
        t.chars()
            .next()
            .map(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
            .unwrap_or(false)
            || lower.starts_with("● agent(")
            || lower.starts_with("• agent(")
            || (lower.starts_with("esc to cancel")
                && (lower.contains("subagent(s)") || lower.contains(" · ")))
    });
    if let Some(bare_pos) = bottom_12.iter().rposition(|l| is_cli_input_prompt_line(l)) {
        let below_bare = &bottom_12[bare_pos..];
        let below_has_explicit_dialog = below_bare.iter().any(|l| {
            let lower = l.to_ascii_lowercase();
            lower.contains("allow calling this tool")
                || lower.contains("allow tool call")
                || lower.contains("allow this tool")
                || lower.contains("do you want to proceed")
                || lower.contains("yes, allow")
                || lower.contains("allow once")
                || lower.contains("allow for this session")
                || lower.contains("don't ask again")
                || lower.contains("don\u{2019}t ask again")
                || lower.contains("yes, i accept")
                || line_ends_with_yn_prompt(l)
        });
        if has_agy_working_chrome && !below_has_explicit_dialog {
            return None;
        }
    }

    let tail_start = non_empty.len().saturating_sub(14);
    let tail = &non_empty[tail_start..];

    let strip_box_edges = |line: &str| -> String {
        line.trim()
            .trim_start_matches(['│', '┃', '╭', '╰', '├', ' '])
            .trim_end_matches(['│', '┃', '╮', '╯', '┤', ' '])
            .trim()
            .to_string()
    };

    let is_tui_chrome_noise = |line: &str| -> bool {
        let lower = line.to_ascii_lowercase();
        if lower.contains("shift+tab to cycle")
            || lower.contains("? for shortcuts")
            || lower.contains("esc to interrupt")
            || lower.contains("bypass permissions on")
            || lower.contains("↓ to manage")
            || lower.contains("/tasks to see subagents")
            || (lower.contains("waiting for") && lower.contains("background agent"))
            || lower.contains("ctrl+o to expand")
            || lower.contains("ctrl+e to expand")
            || (lower.starts_with("esc to cancel")
                && (lower.contains("subagent(s)") || lower.contains(" · ")))
        {
            return true;
        }
        if (lower.contains(" in |") || lower.contains(" in ·"))
            && (lower.contains(" out") || lower.contains(" thinking") || lower.contains(" cached"))
        {
            return true;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("○ ")
            || trimmed.starts_with('\u{25ef}')
            || trimmed == "● main"
            || trimmed == "• main"
            || trimmed.starts_with("✔ ")
            || trimmed.starts_with("✓ ")
            || trimmed.starts_with("⎿ ")
            || lower.starts_with("● agent(")
            || lower.starts_with("• agent(")
            || (trimmed.starts_with("↓ ") && lower.contains("more"))
            || trimmed
                .chars()
                .next()
                .map(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
                .unwrap_or(false)
        {
            return true;
        }
        false
    };

    let mut clean_lines: Vec<String> = Vec::with_capacity(tail.len());
    for raw in tail {
        let cleaned = strip_box_edges(raw);
        if cleaned.is_empty() || is_tui_rule_line(&cleaned) || is_tui_chrome_noise(&cleaned) {
            continue;
        }
        clean_lines.push(cleaned);
    }
    if clean_lines.is_empty() {
        return None;
    }

    if let Some(dialog_start) = clean_lines.iter().rposition(|l| {
        let low = l.to_ascii_lowercase();
        low == "mcp"
            || low.starts_with("mcp tool")
            || low.starts_with("tool:")
            || low == "bash command"
            || low == "edit file"
            || low == "write file"
            || low.starts_with("warning: claude code")
    }) {
        clean_lines = clean_lines[dialog_start..].to_vec();
    }

    let joined_lower = clean_lines
        .iter()
        .map(|l| l.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\n");

    let is_bypass_dialog = (joined_lower.contains("bypass permissions")
        && (joined_lower.contains("yes, i accept")
            || joined_lower.contains("no, exit")
            || joined_lower.contains("bypass permissions mode")))
        || joined_lower.contains("yes, i accept");

    let has_yn = clean_lines
        .iter()
        .rev()
        .take(3)
        .any(|l| line_ends_with_yn_prompt(l));

    // Extract numbered options like `❯ 1. Yes`, `2. Yes, and don't ask again`, `3. No`
    let mut options: Vec<String> = Vec::new();
    for line in &clean_lines {
        let stripped = line
            .trim_start_matches(['❯', '>', '▸', '›', '●', '•', '*', ' '])
            .trim();
        let bytes = stripped.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_digit()
            && (bytes[1] == b'.' || bytes[1] == b')')
            && bytes[2] == b' '
        {
            options.push(stripped.to_string());
        }
    }

    let starts_with_word = |text: &str, word: &str| -> bool {
        text.strip_prefix(word).is_some_and(|rest| {
            rest.is_empty()
                || rest.starts_with(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        })
    };
    let has_approval_option = options.iter().any(|opt| {
        // Require the option body (after `N. ` / `N) `) to *start* with an approval choice word
        // rather than matching the word "approve" buried inside a numbered prose paragraph like
        // `2. Tell me it's running. I'll have the access request sent, and you approve it...`.
        let body = opt.get(3..).unwrap_or("").trim_start().to_ascii_lowercase();
        starts_with_word(&body, "yes")
            || starts_with_word(&body, "allow")
            || starts_with_word(&body, "approve")
            || starts_with_word(&body, "deny")
            || starts_with_word(&body, "reject")
            || starts_with_word(&body, "always")
            || starts_with_word(&body, "once")
            || starts_with_word(&body, "accept")
    });

    let has_option_1_yes = options.iter().any(|opt| {
        opt.strip_prefix("1.")
            .or_else(|| opt.strip_prefix("1)"))
            .is_some_and(|rest| {
                starts_with_word(&rest.trim_start().to_ascii_lowercase(), "yes")
            })
    });

    let has_menu_trigger_phrase = joined_lower.contains("do you want to proceed")
        || joined_lower.contains("allow calling this tool")
        || joined_lower.contains("allow tool call")
        || joined_lower.contains("allow this tool")
        || joined_lower.contains("yes, allow")
        || joined_lower.contains("don't ask again")
        || joined_lower.contains("don\u{2019}t ask again")
        || joined_lower.contains("allow once")
        || joined_lower.contains("allow for this session");

    let has_explicit_trigger = (!options.is_empty() && has_menu_trigger_phrase)
        || has_option_1_yes
        || has_yn
        || is_bypass_dialog
        || (joined_lower.contains("approve")
            && (has_approval_option || has_yn || joined_lower.contains("approve?")));

    if !has_explicit_trigger {
        return None;
    }

    if options.is_empty() && has_yn {
        options = vec!["Yes (y)".to_string(), "No (n)".to_string()];
    }

    // Attempt to identify the tool name from dialog headers/lines.
    let known_tools = [
        "Bash",
        "Edit",
        "Write",
        "MultiEdit",
        "NotebookEdit",
        "Read",
        "WebFetch",
        "WebSearch",
        "Agent",
        "Task",
        "run_command",
        "write_to_file",
        "replace_file_content",
        "multi_replace_file_content",
    ];
    let mut tool_name: Option<String> = None;
    for line in &clean_lines {
        if let Some(idx) = line.find("mcp__") {
            let rest = &line[idx..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !name.is_empty() {
                tool_name = Some(name);
                break;
            }
        }
        let trimmed = line.trim_start_matches(['●', '•', '⚡', '🔧', ' ']).trim();
        let lower = trimmed.to_ascii_lowercase();
        // AGY MCP tool lines: standalone `<server>/<tool>` (e.g. `metrodeck/git_list_resources`)
        // or quoted `always allow tool '<server>/<tool>'`
        if !trimmed.contains(' ') && trimmed.contains('/') {
            let mut parts = trimmed.split('/');
            if let (Some(ns), Some(tool), None) = (parts.next(), parts.next(), parts.next()) {
                let valid_seg = |s: &str| {
                    !s.is_empty()
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
                };
                if valid_seg(ns) && valid_seg(tool) {
                    tool_name = Some(trimmed.to_string());
                    break;
                }
            }
        }
        if let Some(idx) = lower.find("allow tool '") {
            let rest = &trimmed[idx + "allow tool '".len()..];
            if let Some(end) = rest.find('\'') {
                let t = rest[..end].trim();
                if !t.is_empty() {
                    tool_name = Some(t.to_string());
                    break;
                }
            }
        }
        if let Some(after_tool) = lower.strip_prefix("tool:") {
            let t = trimmed[trimmed.len() - after_tool.len()..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            if !t.is_empty() {
                tool_name = Some(t.to_string());
                break;
            }
        }
        for kt in known_tools {
            let kt_lower = kt.to_ascii_lowercase();
            if lower == kt_lower
                || lower.starts_with(&format!("{kt_lower}("))
                || lower.starts_with(&format!("{kt_lower} "))
                || lower.starts_with(&format!("allow {kt_lower}"))
                || lower.starts_with(&format!("run {kt_lower}"))
            {
                tool_name = Some(kt.to_string());
                break;
            }
        }
        if tool_name.is_some() {
            break;
        }
    }

    let kind = if is_bypass_dialog {
        "bypass_permissions"
    } else if joined_lower.contains("allow")
        || joined_lower.contains("proceed")
        || joined_lower.contains("approve")
        || joined_lower.contains("permission")
        || tool_name.is_some()
    {
        "permission"
    } else if has_yn {
        "confirmation"
    } else if !options.is_empty() {
        "choice"
    } else {
        "confirmation"
    };

    let prompt_lines: Vec<&str> = clean_lines
        .iter()
        .map(String::as_str)
        .filter(|l| {
            let stripped = l.trim_start_matches(['❯', '>', '▸', '›', '●', '•', '*', ' ']).trim();
            let is_opt = options.iter().any(|o| o == stripped);
            let low = stripped.to_ascii_lowercase();
            !is_opt
                && low != "esc to cancel"
                && !low.starts_with("esc to cancel")
                && !low.contains("↑/↓ navigate")
                && !low.contains("tab amend")
        })
        .collect();

    let raw_prompt_text = if prompt_lines.is_empty() {
        clean_lines.join("\n")
    } else {
        let start = prompt_lines.len().saturating_sub(8);
        prompt_lines[start..].join("\n")
    };
    let prompt_text: String = raw_prompt_text.chars().take(600).collect();

    Some(InteractivePromptInfo {
        kind: kind.to_string(),
        prompt_text,
        options,
        tool_name,
    })
}

/// Send an interactive approval / confirmation response into a live agent tmux session.
/// Supports:
/// - `allow_once` -> `"1"` (or `"y"` for `[y/n]` prompts) + Enter
/// - `allow_always` -> `"2"` + Enter
fn normalize_prompt_signature(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn recent_answered_tui_prompts(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, std::time::Instant)>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static ANSWERED: OnceLock<Mutex<HashMap<String, (String, std::time::Instant)>>> =
        OnceLock::new();
    ANSWERED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prompt_matches_expected(live_prompt_text: &str, expected: Option<&str>) -> bool {
    let Some(exp) = expected.map(normalize_prompt_signature).filter(|s| !s.is_empty()) else {
        return true;
    };
    let live = normalize_prompt_signature(live_prompt_text);
    if live.is_empty() {
        return false;
    }
    live == exp || live.contains(&exp) || exp.contains(&live)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApprovalKeyPlan {
    /// Send a literal choice key (`"1"`, `"2"`, `"y"`, etc.) followed by `Enter`, plus an optional
    /// 1-based option index for arrow-key (`Down` * (idx-1) + `Enter`) retry if Ink/Bubbletea
    /// didn't dismiss on the numeric hotkey.
    KeyThenEnter {
        key: String,
        option_index: Option<usize>,
    },
    /// Send `Down` arrow(s) + `Enter` (e.g. Claude's `Bypass Permissions` dialog where option 1 is
    /// `No, exit` and option 2 is `Yes, I accept`), with optional digit fallback.
    DownThenEnter {
        downs: usize,
        fallback_digit: Option<String>,
    },
    /// Send `Escape` (with optional `No` / `Deny` option digit fallback if Escape is ignored).
    Escape {
        fallback_digit: Option<String>,
    },
    /// Deliver custom free-form text + `Enter`.
    CustomText(String),
}

fn find_option_number_matching(
    options: &[String],
    predicate: impl Fn(&str) -> bool,
) -> Option<usize> {
    for opt in options {
        let trimmed = opt.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_digit()
            && (bytes[1] == b'.' || bytes[1] == b')')
            && bytes[2] == b' '
        {
            let idx = (bytes[0] - b'0') as usize;
            let body = trimmed[3..].trim().to_ascii_lowercase();
            if idx >= 1 && predicate(&body) {
                return Some(idx);
            }
        }
    }
    None
}

pub(crate) fn resolve_approval_key_plan(
    live_prompt: &InteractivePromptInfo,
    pane_lower: &str,
    choice: &str,
) -> ApprovalKeyPlan {
    let normalized = choice.trim().to_ascii_lowercase();
    let is_yn_only = (pane_lower.contains("[y/n]") || pane_lower.contains("(y/n)"))
        && !pane_lower.contains("1. ");
    let is_bypass = live_prompt.kind == "bypass_permissions"
        || (pane_lower.contains("yes, i accept") && pane_lower.contains("no, exit"));

    if is_bypass {
        let accept_idx = find_option_number_matching(&live_prompt.options, |b| {
            b.contains("yes, i accept") || b.starts_with("yes")
        })
        .unwrap_or(2);
        let exit_idx = find_option_number_matching(&live_prompt.options, |b| {
            b.contains("no, exit") || b.starts_with("no")
        })
        .unwrap_or(1);
        return match normalized.as_str() {
            "allow_once" | "allow_always" | "yes" | "approve" | "always" => {
                ApprovalKeyPlan::DownThenEnter {
                    downs: accept_idx.saturating_sub(1),
                    fallback_digit: Some(accept_idx.to_string()),
                }
            }
            "deny" | "no" | "cancel" | "reject" => ApprovalKeyPlan::KeyThenEnter {
                key: exit_idx.to_string(),
                option_index: Some(exit_idx),
            },
            "option_1" | "option_2" | "option_3" | "option_4" | "option_5" | "option_6" => {
                let digit = normalized["option_".len()..].to_string();
                let idx = digit.parse::<usize>().ok();
                ApprovalKeyPlan::KeyThenEnter {
                    key: digit,
                    option_index: idx,
                }
            }
            _ => ApprovalKeyPlan::CustomText(choice.trim().to_string()),
        };
    }

    match normalized.as_str() {
        "allow_once" | "yes" | "approve" => {
            if is_yn_only {
                ApprovalKeyPlan::KeyThenEnter {
                    key: "y".into(),
                    option_index: None,
                }
            } else {
                let idx = find_option_number_matching(&live_prompt.options, |b| {
                    (b.starts_with("yes") || b.starts_with("allow"))
                        && !b.contains("always")
                        && !b.contains("don't ask")
                        && !b.contains("don\u{2019}t ask")
                })
                .unwrap_or(1);
                ApprovalKeyPlan::KeyThenEnter {
                    key: idx.to_string(),
                    option_index: Some(idx),
                }
            }
        }
        "allow_always" | "always" => {
            if pane_lower.contains("3. yes, and always allow") && pane_lower.contains("persist") {
                ApprovalKeyPlan::KeyThenEnter {
                    key: "3".into(),
                    option_index: Some(3),
                }
            } else {
                let idx = find_option_number_matching(&live_prompt.options, |b| {
                    b.contains("always")
                        || b.contains("don't ask")
                        || b.contains("don\u{2019}t ask")
                        || b.contains("for this session")
                })
                .unwrap_or(2);
                ApprovalKeyPlan::KeyThenEnter {
                    key: idx.to_string(),
                    option_index: Some(idx),
                }
            }
        }
        "deny" | "no" | "cancel" | "reject" => {
            if is_yn_only {
                ApprovalKeyPlan::KeyThenEnter {
                    key: "n".into(),
                    option_index: None,
                }
            } else {
                let deny_idx = find_option_number_matching(&live_prompt.options, |b| {
                    b.starts_with("no") || b.starts_with("deny") || b.starts_with("reject")
                });
                ApprovalKeyPlan::Escape {
                    fallback_digit: deny_idx.map(|i| i.to_string()),
                }
            }
        }
        "option_1" | "option_2" | "option_3" | "option_4" | "option_5" | "option_6" => {
            let digit = normalized["option_".len()..].to_string();
            let idx = digit.parse::<usize>().ok();
            ApprovalKeyPlan::KeyThenEnter {
                key: digit,
                option_index: idx,
            }
        }
        _ => ApprovalKeyPlan::CustomText(choice.trim().to_string()),
    }
}

/// Send an interactive approval response into the agent's live tmux pane.
///
/// Idempotent across multiple connected devices:
/// - Verifies an active interactive permission dialog is actually still present in the pane.
/// - If `expected_prompt_text` is provided, verifies it matches the live dialog so a stale click
///   from another PC can never approve a *subsequent* permission prompt.
/// - Suppresses duplicate responses for the exact same dialog within a 4s redraw window.
/// - Verifies the dialog actually dismissed (falling back to arrow navigation + `Enter` if a
///   headless TUI ignored the numeric hotkey) and re-arms the turn watcher so Chat continues
///   streaming and draining queued prompts without needing the Terminal tab open.
pub async fn send_approval_response_to_tmux(
    state: &AppState,
    agent_id: &str,
    choice: &str,
    expected_prompt_text: Option<&str>,
) -> Result<bool, String> {
    let lock = tmux_send_lock(agent_id);
    let _guard = lock.lock().await;

    let spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;
    let sess_name = tmux_session_name(agent_id, spec.clawtree_session.as_deref());
    let exec_target = spec.execution_target;
    let exec_distro = spec.execution_distro.as_deref();
    let exact_sess = format!("={sess_name}");

    let exists = has_session_for(&exact_sess, exec_target, exec_distro).await;
    if !exists {
        return Ok(false);
    }

    let exact_target = exact_tmux_pane_target(&sess_name);
    exit_tmux_copy_mode_for(&exact_target, exec_target, exec_distro).await;
    let pane = capture_pane_plain_for(&exact_target, exec_target, exec_distro)
        .await
        .unwrap_or_default();

    // Idempotency guard: if no live interactive prompt is visible on screen anymore (already
    // answered on another PC or in tmux directly), OR if a different prompt replaced it, ignore!
    let Some(live_prompt) = detect_interactive_prompt_in_pane(&pane) else {
        return Ok(false);
    };
    if !prompt_matches_expected(&live_prompt.prompt_text, expected_prompt_text) {
        return Ok(false);
    }
    let live_sig = format!(
        "{}:{}",
        live_prompt.kind,
        normalize_prompt_signature(&live_prompt.prompt_text)
    );
    {
        let guard = recent_answered_tui_prompts()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((prev_sig, prev_at)) = guard.get(agent_id) {
            if *prev_sig == live_sig && prev_at.elapsed() < std::time::Duration::from_secs(4) {
                return Ok(false);
            }
        }
    }

    let pane_lower = pane.to_ascii_lowercase();
    let in_pty = is_session_in_pty(&sess_name, exec_target).await;
    let send_literal = |txt: &str| {
        let target_owned = exact_target.clone();
        let txt_owned = txt.to_string();
        async move {
            if in_pty {
                crate::pty_backend::PtyPool::global()
                    .send_raw(&target_owned, txt_owned.as_bytes())
                    .await
                    .map(|_| ())
            } else {
                let mut cmd = tmux_command_for(exec_target, exec_distro);
                cmd.args(["send-keys", "-t", &target_owned, "-l", "--", &txt_owned]);
                run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("tmux send-keys failed: {e}"))
            }
        }
    };
    let send_special_key = |key_name: &str| {
        let target_owned = exact_target.clone();
        let key_owned = key_name.to_string();
        async move {
            if in_pty {
                crate::pty_backend::PtyPool::global()
                    .send_key(&target_owned, &key_owned)
                    .await
            } else {
                let mut cmd = tmux_command_for(exec_target, exec_distro);
                cmd.args(["send-keys", "-t", &target_owned, &key_owned]);
                run_tmux_output_with_timeout(&mut cmd, TMUX_READ_TIMEOUT)
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("tmux {key_owned} failed: {e}"))
            }
        }
    };

    let normalized = choice.trim().to_ascii_lowercase();
    let plan = resolve_approval_key_plan(&live_prompt, &pane_lower, choice);
    match &plan {
        ApprovalKeyPlan::KeyThenEnter { key, .. } => {
            send_literal(key).await?;
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
        }
        ApprovalKeyPlan::DownThenEnter { downs, .. } => {
            for _ in 0..*downs {
                send_special_key("Down").await?;
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
        }
        ApprovalKeyPlan::Escape { .. } => {
            send_special_key("Escape").await?;
        }
        ApprovalKeyPlan::CustomText(custom) => {
            if !custom.is_empty() {
                let _ = deliver_text_to_tmux_for(&exact_target, custom, exec_target, exec_distro)
                    .await?;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
            }
        }
    }

    // Verify the interactive prompt actually dismissed. Headless Ink/Bubbletea/ratatui TUIs
    // (before a terminal client has attached and focused) occasionally ignore numeric hotkeys
    // or only highlight the selected row until `Down` + `Enter` is pressed. If the exact same
    // dialog is still on screen after 260ms, perform one clean fallback key sequence.
    let mut prompt_cleared = true;
    tokio::time::sleep(std::time::Duration::from_millis(260)).await;
    if let Ok(after) = capture_pane_plain_for(&exact_target, exec_target, exec_distro).await {
        let still_same_prompt = detect_interactive_prompt_in_pane(&after).is_some_and(|p| {
            format!("{}:{}", p.kind, normalize_prompt_signature(&p.prompt_text)) == live_sig
        });
        if still_same_prompt {
            match &plan {
                ApprovalKeyPlan::KeyThenEnter {
                    option_index: Some(idx),
                    ..
                } => {
                    for _ in 0..idx.saturating_sub(1) {
                        let _ = send_special_key("Down").await;
                        tokio::time::sleep(std::time::Duration::from_millis(55)).await;
                    }
                    let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
                }
                ApprovalKeyPlan::DownThenEnter {
                    fallback_digit: Some(digit),
                    ..
                } => {
                    let _ = send_literal(digit).await;
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
                }
                ApprovalKeyPlan::Escape {
                    fallback_digit: Some(digit),
                } => {
                    let _ = send_literal(digit).await;
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
                }
                _ => {
                    let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(240)).await;
            if let Ok(after_retry) =
                capture_pane_plain_for(&exact_target, exec_target, exec_distro).await
            {
                let still_stuck =
                    detect_interactive_prompt_in_pane(&after_retry).is_some_and(|p| {
                        format!("{}:{}", p.kind, normalize_prompt_signature(&p.prompt_text))
                            == live_sig
                    });
                if still_stuck {
                    prompt_cleared = false;
                }
            }
        }
    }

    if !prompt_cleared {
        tracing::warn!(
            agent_id = %agent_id,
            tmux_session = %sess_name,
            choice = %normalized,
            "interactive permission prompt remained visible after approval delivery and fallback"
        );
        return Ok(false);
    }

    {
        let mut guard = recent_answered_tui_prompts()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(agent_id.to_string(), (live_sig, std::time::Instant::now()));
    }

    let project_id = spec.project_id.clone();
    let _ = state.store.update_entity_status(agent_id, EntityStatus::Working);
    let _ = state
        .store
        .update_agent_session_status(agent_id, EntityStatus::Working);
    let _ = state.store.append_event(
        "agent.approval_responded",
        Some(agent_id.to_string()),
        project_id.clone(),
        serde_json::json!({
            "agent_id": agent_id,
            "choice": normalized,
        }),
    );
    let _ = state.store.append_event(
        "agent.status_changed",
        Some(agent_id.to_string()),
        project_id,
        serde_json::json!({ "status": EntityStatus::Working, "approval_response": normalized }),
    );

    // Re-arm the turn watcher so Chat keeps streaming output, surfaces any chained permission
    // prompts over SSE, settles cleanly to Idle, and drains queued prompts without needing the
    // user to open the Terminal tab.
    crate::engine::resume_tmux_turn_watcher_after_approval(state.clone(), agent_id.to_string());

    Ok(true)
}

fn is_sensitive_cli_flag_name(flag: &str) -> bool {
    let lower = flag.to_ascii_lowercase();
    let Some(name) = lower.strip_prefix("--") else {
        return false;
    };
    name == "pass"
        || name == "auth"
        || name == "bearer"
        || name == "cookie"
        || name == "user"
        || name.contains("token")
        || name.contains("password")
        || name.contains("passwd")
        || name.contains("secret")
        || name.contains("api-key")
        || name.contains("apikey")
        || name.contains("api_key")
        || name.contains("private-key")
        || name.contains("private_key")
        || name.contains("access-key")
        || name.contains("access_key")
        || name.contains("credential")
        || name.contains("authorization")
}

/// Match single-dash credential flags (`-u`, `-p`, `-a`) in either separate (`-p secret`)
/// or attached (`-psecret`, `-p=secret`, `-uuser:pass`) form.
fn match_sensitive_short_flag(tok: &str) -> Option<(String, bool)> {
    let bytes = tok.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'-' || bytes[1] == b'-' {
        return None;
    }
    let flag_ch = bytes[1] as char;
    if !matches!(flag_ch, 'u' | 'p' | 'a') {
        return None;
    }
    if bytes.len() == 2 {
        return Some((tok.to_string(), true));
    }
    if bytes[2] == b'=' {
        return Some((format!("-{flag_ch}=***"), false));
    }
    Some((format!("-{flag_ch}***"), false))
}

fn is_sensitive_header_name(header_lower: &str) -> bool {
    matches!(
        header_lower,
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "private-token"
            | "x-auth-token"
            | "x-access-token"
            | "cookie"
    )
}

fn is_auth_scheme_token(lower: &str) -> bool {
    matches!(
        lower,
        "bearer" | "basic" | "token" | "digest" | "apikey" | "api-key" | "aws4-hmac-sha256"
    )
}

fn is_sensitive_env_key(key: &str) -> bool {
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || upper.contains("API_KEY")
        || upper.contains("APIKEY")
        || upper.contains("PRIVATE_KEY")
        || upper.contains("CREDENTIAL")
        || upper.contains("AUTHORIZATION")
}

fn redact_url_userinfo(tok: &str) -> String {
    let Some(scheme_pos) = tok.find("://") else {
        return tok.to_string();
    };
    let after_scheme = &tok[scheme_pos + 3..];
    let authority_end = after_scheme
        .find(|c| matches!(c, '/' | '?' | '#' | '\'' | '"'))
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let Some(at_pos) = authority.rfind('@') else {
        return tok.to_string();
    };
    let userinfo = &authority[..at_pos];
    let redacted_userinfo = if let Some((user, _pass)) = userinfo.split_once(':') {
        format!("{user}:***")
    } else {
        "***".to_string()
    };
    format!(
        "{}{}{}",
        &tok[..scheme_pos + 3],
        redacted_userinfo,
        &after_scheme[at_pos..]
    )
}

/// Security (SRV-R5-L1 & SRV-R6-L1): Redact sensitive CLI flag values (`--token`, `--password`,
/// `--secret`, `--api-key`, `--user`, single-dash `-u`/`-p`/`-a`, inline `KEY=VALUE` secrets,
/// `Authorization: Bearer|Basic|Token`, `X-Api-Key:`, `Private-Token:`, `Cookie:`, and
/// `://user:pass@` URLs) before returning process commands in `AgentBackgroundShell.command`.
fn redact_proc_command(raw: &str) -> String {
    let mut out = Vec::new();
    let mut redact_next = false;
    let mut expect_auth_scheme = false;
    let mut redact_cookie_continuation = false;
    for tok in raw.split_whitespace() {
        let stripped_quotes = tok.trim_matches(|c| c == '\'' || c == '"');
        let lower_unquoted = stripped_quotes.to_ascii_lowercase();

        if expect_auth_scheme {
            expect_auth_scheme = false;
            if is_auth_scheme_token(&lower_unquoted) {
                out.push(tok.to_string());
                redact_next = true;
                continue;
            }
            if !tok.starts_with('-') {
                out.push("***".to_string());
                continue;
            }
        }

        if redact_next {
            if tok.starts_with("--") || (tok.starts_with('-') && tok.len() == 2) {
                redact_next = false;
                redact_cookie_continuation = false;
            } else {
                out.push("***".to_string());
                if redact_cookie_continuation && stripped_quotes.ends_with(';') {
                    // Continue redacting semicolon-delimited cookie pairs (e.g. `Cookie: a=1; b=2`)
                    redact_next = true;
                } else {
                    redact_next = false;
                    redact_cookie_continuation = false;
                }
                continue;
            }
        }

        if lower_unquoted == "bearer" {
            out.push(tok.to_string());
            redact_next = true;
            continue;
        }

        // Sensitive HTTP headers (`Authorization:`, `X-Api-Key:`, `Private-Token:`, `Cookie:`, etc.)
        if let Some((hdr_name, hdr_rest)) = stripped_quotes.split_once(':') {
            let hdr_lower = hdr_name.trim().to_ascii_lowercase();
            if is_sensitive_header_name(&hdr_lower) {
                let rest_trimmed = hdr_rest.trim();
                let is_auth_hdr =
                    hdr_lower == "authorization" || hdr_lower == "proxy-authorization";
                if rest_trimmed.is_empty() {
                    out.push(tok.to_string());
                    if is_auth_hdr {
                        expect_auth_scheme = true;
                    } else {
                        redact_next = true;
                        redact_cookie_continuation = hdr_lower == "cookie";
                    }
                } else if is_auth_hdr && is_auth_scheme_token(&rest_trimmed.to_ascii_lowercase()) {
                    out.push(tok.to_string());
                    redact_next = true;
                } else {
                    out.push(format!("{hdr_name}:***"));
                    if hdr_lower == "cookie" && rest_trimmed.ends_with(';') {
                        redact_next = true;
                        redact_cookie_continuation = true;
                    }
                }
                continue;
            }
        }

        if let Some((flag, _val)) = tok.split_once('=') {
            if is_sensitive_cli_flag_name(flag) {
                out.push(format!("{flag}=***"));
                continue;
            }
            if is_sensitive_env_key(flag) {
                out.push(format!("{flag}=***"));
                continue;
            }
        }
        if is_sensitive_cli_flag_name(tok) {
            out.push(tok.to_string());
            redact_next = true;
            continue;
        }
        if let Some((replacement, mask_next)) = match_sensitive_short_flag(tok) {
            out.push(replacement);
            redact_next = mask_next;
            continue;
        }
        if tok.contains("://") && tok.contains('@') {
            out.push(redact_url_userinfo(tok));
            continue;
        }
        out.push(tok.to_string());
    }
    out.join(" ")
}

fn read_proc_command(pid: u32) -> Option<(String, String)> {
    let stat_raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Process state char sits right after the last ')' in `/proc/<pid>/stat`
    let state_char = stat_raw
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.trim_start().chars().next())
        .unwrap_or('S');
    if state_char == 'Z' || state_char == 'X' {
        return None;
    }
    let status = if state_char == 'T' || state_char == 't' {
        "stopped".to_string()
    } else {
        "running".to_string()
    };

    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .map(|bytes| {
            bytes
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let cmd = if !cmdline.trim().is_empty() {
        redact_proc_command(cmdline.trim())
            .chars()
            .take(200)
            .collect()
    } else {
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    if cmd.is_empty() {
        return None;
    }
    Some((cmd, status))
}

/// A process's parent, from the contents of `/proc/<pid>/stat`.
///
/// Split out from the file read so the field arithmetic can be tested: `comm` is parenthesised
/// and may itself contain spaces and parens, so the fields can only be counted from the *last*
/// `)`. After it they are `state ppid ...`, making `ppid` the second token — an off-by-one here
/// returns the process state as a pid, the collapse quietly stops collapsing, and every test that
/// passes triples directly still passes.
pub(crate) fn parse_proc_stat_ppid(stat: &str) -> Option<u32> {
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse().ok()
}

/// A process's parent, from `/proc/<pid>/stat`.
fn read_proc_ppid(pid: u32) -> Option<u32> {
    parse_proc_stat_ppid(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Collapse a process tree into the jobs that were actually launched.
///
/// Walking descendants and counting each one answers "how many processes are alive", which is a
/// different question. One background job is a tree: a poll loop waiting between checks is `bash`
/// plus a `sleep`; a build is `npm` plus `node` plus however many workers it forks. Counting every
/// node reports a single job as several — which is how one CI watcher came to be advertised as
/// "2 background jobs".
///
/// So a process whose parent is already counted belongs to that parent's job. Expects
/// parent-before-child order, which is what `collect_descendant_pids` produces.
pub(crate) fn select_background_job_pids(procs: &[(u32, u32, String)]) -> Vec<u32> {
    let mut claimed: HashSet<u32> = HashSet::new();
    let mut roots = Vec::new();
    for (pid, ppid, cmd) in procs {
        if is_primary_agent_or_mcp_process(cmd) {
            // Not a job, and not a job's owner either: a shell it started is its own root. Leaving
            // it unclaimed is what lets that happen.
            continue;
        }
        if claimed.contains(ppid) {
            // Part of a job already counted. Still claimed, so its own children collapse too.
            claimed.insert(*pid);
            continue;
        }
        claimed.insert(*pid);
        roots.push(*pid);
    }
    roots
}

fn is_primary_agent_or_mcp_process(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    let bin = first.rsplit('/').next().unwrap_or(first);
    if matches!(bin, "claude" | "agy" | "codex" | "ae-daemon" | "tmux") {
        return true;
    }
    if lower.contains("ae-daemon --mcp")
        || lower.contains("antigravity-cli")
        || lower.contains("@anthropic-ai/claude-code")
        || lower.contains("/claude-code/")
        || lower.contains("/@openai/codex")
    {
        return true;
    }
    false
}

#[derive(Clone)]
struct CachedClaudeSubagentFacts {
    len: u64,
    mtime: SystemTime,
    name: String,
    summary: Option<String>,
    last_stop_reason: Option<String>,
}

static SUBAGENT_JSONL_DISK_READS: AtomicU64 = AtomicU64::new(0);

/// Total Claude subagent JSONL disk reads performed by this process (for metrics & regression tests).
pub fn subagent_jsonl_disk_read_count() -> u64 {
    SUBAGENT_JSONL_DISK_READS.load(Ordering::Relaxed)
}

fn claude_subagent_jsonl_cache() -> &'static Mutex<HashMap<PathBuf, CachedClaudeSubagentFacts>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedClaudeSubagentFacts>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn inspect_claude_subagent_jsonl(path: &Path) -> Option<AgentSubagentInfo> {
    let id = path.file_stem()?.to_string_lossy().to_string();
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let len = meta.len();
    let age_secs = SystemTime::now()
        .duration_since(mtime)
        .unwrap_or_default()
        .as_secs();

    let cached_facts = claude_subagent_jsonl_cache().lock().ok().and_then(|guard| {
        guard
            .get(path)
            .filter(|entry| entry.len == len && entry.mtime == mtime)
            .cloned()
    });

    let facts = if let Some(hit) = cached_facts {
        hit
    } else {
        SUBAGENT_JSONL_DISK_READS.fetch_add(1, Ordering::Relaxed);
        let mut f = std::fs::File::open(path).ok()?;
        let mut head_buf = vec![0u8; len.min(8192) as usize];
        let _ = f.read_exact(&mut head_buf);
        let head = String::from_utf8_lossy(&head_buf);

        let mut name = id.clone();
        let mut first_prompt: Option<String> = None;
        for line in head.lines().take(20) {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if let Some(slug) = v
                .get("agentName")
                .or_else(|| v.get("agent_name"))
                .or_else(|| v.get("subagentType"))
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                name = slug.trim().to_string();
            }
            if first_prompt.is_none() && v.get("type").and_then(|x| x.as_str()) == Some("user") {
                let content = v.get("message").and_then(|m| m.get("content"));
                let txt = match content {
                    Some(Value::String(s)) => s.trim().to_string(),
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join(" ")
                        .trim()
                        .to_string(),
                    _ => String::new(),
                };
                if !txt.is_empty() {
                    first_prompt = Some(txt.chars().take(120).collect());
                }
            }
        }

        // Inspect tail to see if subagent already reached `end_turn` or is still running.
        let tail_text = if len > 32 * 1024 {
            let _ = f.seek(SeekFrom::Start(len - 32 * 1024));
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            let s = String::from_utf8_lossy(&buf);
            match s.find('\n') {
                Some(pos) => s[pos + 1..].to_string(),
                None => s.into_owned(),
            }
        } else {
            let _ = f.seek(SeekFrom::Start(0));
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        };

        let mut last_stop_reason: Option<String> = None;
        let mut last_assistant_text: Option<String> = None;
        for line in tail_text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if v.get("type").and_then(|x| x.as_str()) == Some("assistant") {
                if let Some(sr) = v
                    .get("message")
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(|x| x.as_str())
                {
                    last_stop_reason = Some(sr.to_string());
                }
                if let Some(Value::Array(blocks)) =
                    v.get("message").and_then(|m| m.get("content"))
                {
                    for b in blocks {
                        if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                            if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                                let st = t.trim();
                                if !st.is_empty() {
                                    last_assistant_text = Some(st.chars().take(140).collect());
                                }
                            }
                        }
                    }
                }
            }
        }

        let computed = CachedClaudeSubagentFacts {
            len,
            mtime,
            name,
            summary: last_assistant_text.or(first_prompt),
            last_stop_reason,
        };
        if let Ok(mut guard) = claude_subagent_jsonl_cache().lock() {
            if guard.len() >= 2048 && !guard.contains_key(path) {
                guard.clear();
            }
            guard.insert(path.to_path_buf(), computed.clone());
        }
        computed
    };

    let status = if age_secs <= 15 || facts.last_stop_reason.as_deref() == Some("tool_use") {
        "running"
    } else if facts.last_stop_reason.as_deref() == Some("end_turn") {
        "completed"
    } else if age_secs <= 60 {
        "running"
    } else {
        "completed"
    };

    let updated_at = Some(chrono::DateTime::<chrono::Utc>::from(mtime).to_rfc3339());
    Some(AgentSubagentInfo {
        id,
        name: facts.name,
        kind: "claude_subagent".to_string(),
        status: status.to_string(),
        summary: facts.summary,
        updated_at,
        last_stop_reason: facts.last_stop_reason,
        // Stamped once the whole snapshot is assembled, below.
        outstanding: false,
    })
}

/// How long a subagent may go without writing before it is presumed dead rather than working.
///
/// Subagents write as they go, so silence is the only evidence available that one has stopped
/// without saying so. Generous because a subagent can legitimately sit inside one slow tool call.
const SUBAGENT_SILENCE_LIMIT_SECS: i64 = 180;
/// Extended silence bound while the parent ACP child process is actively alive,
/// so long-running tool calls or quiet background tasks do not prematurely vanish
/// after 3 minutes while still expiring abandoned work.
const LIVE_ACP_BACKGROUND_SILENCE_LIMIT_SECS: i64 = 900;

/// The one subagent kind whose liveness is inferred from a file rather than observed.
const KIND_CLAUDE_SUBAGENT: &str = "claude_subagent";

/// Whether a subagent is work the session is still WAITING ON.
///
/// Every source but one reports liveness it actually observed — a spawned worker carries its own
/// reconciled session status, and a TUI dock row is on screen as it is read. Those are taken at
/// their word.
///
/// `claude_subagent` is the exception: it is inferred from a `subagents/*.jsonl` file, and its
/// `status` string answers a different question than this one. That string drives a disclosure
/// panel, where "written to in the last 15 seconds" is a useful meaning of active — so it reports
/// `running` for a subagent that finished moments ago, which is fine to look at and wrong to hold
/// a session open on.
///
/// Two facts measured over 110 real subagent transcripts shape the inference:
///
/// - 109 of 110 ended with `end_turn`, so it is a reliable completion marker and is treated as
///   authoritative however recently the file was touched.
/// - the one exception was abandoned mid `tool_use` and had not been written to for 120 HOURS,
///   yet still reported `running`. Without a silence bound, one of those pins a session in
///   `WaitingOnSubagents` for good — a worse failure than the missed wait this exists to fix.
pub fn subagent_is_outstanding(
    info: &AgentSubagentInfo,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    if info.kind != KIND_CLAUDE_SUBAGENT {
        return info.status == "running";
    }
    if info.last_stop_reason.as_deref() == Some("end_turn") {
        return false;
    }
    let Some(ts) = info
        .updated_at
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    else {
        // A transcript-derived row with no timestamp gives no evidence of life, and a wait
        // claimed on it could never clear.
        return false;
    };
    (now - ts.with_timezone(&chrono::Utc)).num_seconds() <= SUBAGENT_SILENCE_LIMIT_SECS
}

/// Settle, in one pass, which background work is still outstanding.
///
/// The per-row verdict and the total must come from the same instant and the same rule, or the
/// pill and the panel it opens disagree — which is how "5 subagents" ended up above a list
/// containing one running agent.
pub(crate) fn stamp_outstanding_background_work(
    activity: &mut AgentBackgroundActivity,
    now: chrono::DateTime<chrono::Utc>,
) {
    for sa in &mut activity.subagents {
        sa.outstanding = subagent_is_outstanding(sa, now);
    }
    activity.active_count = count_outstanding_background_work(activity, now);
}

/// Background work the session is still waiting on, as opposed to work that was recently active.
///
/// Shells are counted on their own status: those come from `/proc`, so liveness there is a fact
/// rather than an inference.
pub fn count_outstanding_background_work(
    activity: &AgentBackgroundActivity,
    now: chrono::DateTime<chrono::Utc>,
) -> usize {
    activity
        .shells
        .iter()
        .filter(|s| s.status == "running")
        .count()
        + activity
            .subagents
            .iter()
            .filter(|s| subagent_is_outstanding(s, now))
            .count()
}

/// Collect active background shell processes (via tmux panes + `/proc` descendant tree) and
/// subagents (Claude `subagents/*.jsonl` + spawned child worker sessions) for an agent session.
/// Parse live TUI background tasks/shells and subagents rendered in the bottom dock below the
/// bare input prompt (`>` / `❯`) and summarized in the footer (`N subagent(s)`, `N task(s)`,
/// `N background task(s)`, `N local shell(s)`).
/// How far up from the bottom of the pane the CLI's status bar / agent dock can reach.
const BOTTOM_SCAN_LINES: usize = 18;

/// `❯ ` / `› ` / `> ` — the CLI's interactive input prompt.
fn starts_with_tui_prompt(line: &str) -> bool {
    let t = line.trim_start_matches(['│', '┃', ' ']).trim_start();
    t.starts_with('❯') || t.starts_with('›') || t.starts_with('>')
}

/// `● Agent(Checking PathService…)` / `● Task(…)` — the transcript entry Claude Code writes
/// for a spawned sub-agent.
fn is_agent_tool_line(line: &str) -> bool {
    let t = line.trim().trim_start_matches('●').trim_start();
    t.starts_with("Agent(") || t.starts_with("Task(")
}

/// `✳ Waiting for 3 background agents to finish` — Claude Code has said its piece and is now
/// blocked on agents it launched. The turn is very much still open, so this must not be
/// mistaken for a turn summary.
fn is_awaiting_agents_line(line: &str) -> bool {
    let t = line.trim().trim_start_matches(|c: char| !c.is_alphabetic());
    let lower = t.to_ascii_lowercase();
    lower.starts_with("waiting for") && lower.contains("agent") && lower.contains("to finish")
}

/// Whether Claude Code still has sub-agents or background agents in flight.
///
/// Ported from ClawTree's `content_has_running_subagents` (github.com/Sorrer/ClawTree,
/// `src/session/mod.rs`), which carries hard-won knowledge of how the CLI renders this across
/// releases. `parse_tui_background_dock` only reads the footer's `N subagent(s)` / `N task(s)`
/// counters, which AGY draws but Claude Code often does not — so on Claude a turn that was
/// merely waiting on background agents looked idle. The independent signals:
///
/// - one `◯ general-purpose  Sleep 50s probe agent · since 1:12 AM` row per running agent in
///   the panel under the bottom bar. A finished agent's row disappears while the bar's
///   `← 2 agents` counter stays, which is exactly why the counter is not trusted here;
/// - the bar's transient `· /tasks to see subagents` hint, shown only while agents run (the
///   `/tasks` panel may sit below the bar and push it up, so scan the whole bottom block);
/// - `✳ Waiting for 3 background agents to finish` above the input box — background agents
///   (the `↓ to manage` kind) get no bar hint at all, so this is their only signal;
/// - a `● Agent(…)` / `● Task(…)` transcript entry whose result line still reads `⎿  Running…`;
///   Claude Code rewrites it in place to `⎿  Done (…)` once the agent returns.
///
/// `⎿  Running in the background` belongs to a backgrounded Bash tool rather than an agent,
/// which is why the parent tool line has to match as well.
pub fn pane_has_running_subagents(pane_text: &str) -> bool {
    let bottom: Vec<&str> = pane_text
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(BOTTOM_SCAN_LINES)
        .collect();

    // Agent dock rows / `/tasks` hint, scanning up until the input box or a rule ends the block.
    let bar_hint = bottom
        .iter()
        .take_while(|l| {
            let t = l.trim();
            !is_tui_rule_line(t) && !starts_with_tui_prompt(t)
        })
        .any(|line| {
            let t = line.trim_start_matches(['│', '┃', ' ']).trim_start();
            t.starts_with('\u{25ef}') || t.to_ascii_lowercase().contains("to see subagents")
        });
    if bar_hint {
        return true;
    }

    if bottom.iter().any(|l| is_awaiting_agents_line(l)) {
        return true;
    }

    let lines: Vec<&str> = pane_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines.windows(2).any(|w| {
        is_agent_tool_line(w[0]) && {
            let result = w[1].trim().trim_start_matches('\u{23bf}').trim();
            result.starts_with("Running")
        }
    })
}

pub fn parse_tui_background_dock(
    pane_text: &str,
) -> (Vec<AgentBackgroundShell>, Vec<AgentSubagentInfo>, usize) {
    let non_empty: Vec<&str> = pane_text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return (Vec::new(), Vec::new(), 0);
    }

    // Security (SRV-R5-M1): Strictly cap parsed TUI dock counts so malicious terminal output
    // like `999999999999 tasks` can never OOM-crash `metrodeck-daemon`.
    const MAX_PARSED_TUI_DOCK_COUNT: usize = 64;
    let parse_count_before = |lower: &str, needle: &str| -> usize {
        if let Some(pos) = lower.find(needle) {
            let prefix = lower[..pos].trim_end();
            if let Some(num_tok) = prefix.split_whitespace().last() {
                if let Ok(n) = num_tok.parse::<usize>() {
                    return n.min(MAX_PARSED_TUI_DOCK_COUNT);
                }
            }
        }
        0
    };

    // 1. Locate the last bare TUI input prompt (`>` / `❯` / `›` / `»`) in the bottom tail first
    //    so footer counts and dock rows are scanned below it even when Claude Code's expanded
    //    `↓ to manage` background-tasks drawer pushes the footer bar > 4 lines above the bottom.
    let tail_window = &non_empty[non_empty.len().saturating_sub(28)..];
    let prompt_pos = tail_window.iter().rposition(|l| {
        let t = l
            .trim()
            .trim_matches('\u{00a0}')
            .trim_start_matches(['│', '┃', ' '])
            .trim_end_matches(['│', '┃', ' '])
            .trim()
            .trim_matches('\u{00a0}');
        matches!(t, ">" | "❯" | "›" | "»")
    });

    // 2. Scan footer chrome lines for AGY/Claude background counts (`N subagent(s)`, `N subagent`,
    //    `N task(s)`, `N background task(s)`, `N background tasks`, `N local shell(s)`,
    //    `N shells` / `1 shell` on Claude's `bypass permissions on · ... · ↓ to manage` bar).
    let mut footer_subagents: usize = 0;
    let mut footer_tasks: usize = 0;
    let footer_candidates: Vec<&str> = if let Some(pidx) = prompt_pos {
        tail_window[(pidx + 1)..]
            .iter()
            .copied()
            .filter(|l| !is_tui_rule_line(l.trim()))
            .collect()
    } else {
        non_empty
            .iter()
            .rev()
            .copied()
            .filter(|l| !is_tui_rule_line(l.trim()))
            .take(6)
            .collect()
    };
    for line in footer_candidates {
        let trimmed = line.trim();
        // Skip individual dock rows (`◯ ...`, `● Agent(...)`, `● [HH:MM:SS] ...`, `● main`) so
        // phrases like `waiting on 7 shells, 2 subagents` or `Waiting for 1 background task`
        // inside a single agent's description are never double-counted as footer totals.
        if trimmed.starts_with('\u{25ef}')
            || trimmed.starts_with("● ")
            || trimmed.starts_with("• ")
        {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let is_footer_bar = lower.contains("bypass permissions")
            || lower.contains("↓ to manage")
            || lower.contains("? for shortcuts")
            || lower.contains("shift+tab")
            || lower.contains("/agents")
            || lower.contains("/tasks");
        footer_subagents = footer_subagents.max(parse_count_before(&lower, "subagent(s)"));
        if is_footer_bar {
            footer_subagents = footer_subagents
                .max(parse_count_before(&lower, "subagents"))
                .max(parse_count_before(&lower, "subagent"));
        }
        footer_tasks = footer_tasks
            .max(parse_count_before(&lower, "background task(s)"))
            .max(parse_count_before(&lower, "background task"))
            .max(parse_count_before(&lower, "local shell(s)"))
            .max(parse_count_before(&lower, "task(s)"));
        if is_footer_bar {
            footer_tasks = footer_tasks
                .max(parse_count_before(&lower, "shells"))
                .max(parse_count_before(&lower, "shell"));
        }
    }

    let mut shells = Vec::new();
    let mut subagents = Vec::new();
    let mut seen_sub_names: HashSet<String> = HashSet::new();
    let mut seen_shell_cmds: HashSet<String> = HashSet::new();

    if let Some(pidx) = prompt_pos {
        for raw in &tail_window[(pidx + 1)..] {
            let trimmed = raw.trim();
            if is_tui_rule_line(trimmed) {
                continue;
            }
            if let Some(claude_row) = trimmed.strip_prefix('\u{25ef}').map(str::trim) {
                if claude_row.is_empty() {
                    continue;
                }
                let mut parts = claude_row.splitn(2, char::is_whitespace);
                let agent_kind = parts.next().unwrap_or("subagent").trim();
                let desc = parts.next().unwrap_or("").trim();
                let name = if desc.is_empty() {
                    agent_kind.to_string()
                } else {
                    desc.chars().take(80).collect()
                };
                if !seen_sub_names.insert(name.clone()) {
                    continue;
                }
                let idx = subagents.len() + 1;
                subagents.push(AgentSubagentInfo {
                    id: format!("claude-subagent-{idx}"),
                    name,
                    kind: format!("claude:{agent_kind}"),
                    status: "running".to_string(),
                    summary: if desc.is_empty() {
                        None
                    } else {
                        Some(desc.to_string())
                    },
                    updated_at: None,
                    last_stop_reason: None,
                    outstanding: false,
                });
                continue;
            }
            let after_bullet = trimmed
                .strip_prefix("● ")
                .or_else(|| trimmed.strip_prefix("• "))
                .map(str::trim_start);
            let Some(rest) = after_bullet else {
                continue;
            };
            if rest.eq_ignore_ascii_case("main") {
                // Claude Code's expanded `↓ to manage` drawer labels the main thread `● main`.
                continue;
            }
            if let Some(after_agent) = rest.strip_prefix("Agent(") {
                let Some(close_idx) = after_agent.find(')') else {
                    continue;
                };
                let inside = after_agent[..close_idx].trim();
                let trailing = after_agent[close_idx + 1..].trim();
                let (kind, name) = if let Some((ty, role)) = inside.split_once(':') {
                    (format!("agy:{}", ty.trim()), role.trim().to_string())
                } else {
                    ("agy:subagent".to_string(), inside.to_string())
                };
                if name.is_empty() || !seen_sub_names.insert(name.clone()) {
                    continue;
                }
                let summary_clean = trailing.trim_start_matches(['·', '•', ' ']).trim();
                let summary = if summary_clean.is_empty() {
                    None
                } else {
                    Some(summary_clean.to_string())
                };
                let idx = subagents.len() + 1;
                subagents.push(AgentSubagentInfo {
                    id: format!("agy-subagent-{idx}"),
                    name,
                    kind,
                    status: "running".to_string(),
                    summary,
                    updated_at: None,
                    last_stop_reason: None,
                    // Stamped once the whole snapshot is assembled, below.
                    outstanding: false,
                });
            } else {
                // Non-Agent dock row below `>`: AGY background shell / task / timer
                // e.g. `● [01:20:24] 1m 30s timer running` or `● [01:18:05] cargo test --workspace`
                let lower = rest.to_ascii_lowercase();
                if lower.contains("bypass permissions") || lower.contains("shift+tab") {
                    continue;
                }
                let cmd_label = rest.trim().to_string();
                if cmd_label.is_empty() || !seen_shell_cmds.insert(cmd_label.clone()) {
                    continue;
                }
                let idx = shells.len() + 1;
                shells.push(AgentBackgroundShell {
                    id: format!("tui-task-{idx}"),
                    pid: 0,
                    command: cmd_label,
                    status: "running".to_string(),
                    tmux_window: Some("bg-task".to_string()),
                    output_preview: None,
                });
            }
        }
    }

    let total_subs = subagents
        .len()
        .max(footer_subagents.min(MAX_PARSED_TUI_DOCK_COUNT));
    if total_subs > subagents.len() {
        let hidden = (total_subs - subagents.len()).min(MAX_PARSED_TUI_DOCK_COUNT);
        for i in 0..hidden {
            let idx = subagents.len() + 1;
            subagents.push(AgentSubagentInfo {
                id: format!("agy-subagent-hidden-{}", i + 1),
                name: format!("AGY Subagent #{idx}"),
                kind: "agy:subagent".to_string(),
                status: "running".to_string(),
                summary: Some("Running in background (collapsed in TUI)".to_string()),
                updated_at: None,
                last_stop_reason: None,
                // Stamped once the whole snapshot is assembled, below.
                outstanding: false,
            });
        }
    }

    let total_tasks = shells
        .len()
        .max(footer_tasks.min(MAX_PARSED_TUI_DOCK_COUNT));
    if total_tasks > shells.len() {
        let hidden = (total_tasks - shells.len()).min(MAX_PARSED_TUI_DOCK_COUNT);
        for i in 0..hidden {
            let idx = shells.len() + 1;
            shells.push(AgentBackgroundShell {
                id: format!("tui-task-hidden-{}", i + 1),
                pid: 0,
                command: format!("Background task #{idx} (collapsed in TUI)"),
                status: "running".to_string(),
                tmux_window: Some("bg-task".to_string()),
                output_preview: None,
            });
        }
    }

    let total_active = total_subs + total_tasks;
    (shells, subagents, total_active)
}

/// Parse live AGY (`antigravity-cli`) background subagents displayed in the bottom TUI dock.
pub fn parse_agy_subagents_from_pane(pane_text: &str) -> (Vec<AgentSubagentInfo>, usize) {
    let (_, subagents, _) = parse_tui_background_dock(pane_text);
    let count = subagents.len();
    (subagents, count)
}

/// Cached AGY `transcript.jsonl` background-work scan keyed by `(path, len, mtime)`.
#[derive(Clone)]
struct CachedAgyTranscriptBg {
    len: u64,
    mtime: SystemTime,
    shells: Vec<(AgentBackgroundShell, Option<String>)>,
    subagents: Vec<AgentSubagentInfo>,
}

fn agy_transcript_bg_cache() -> &'static Mutex<HashMap<PathBuf, CachedAgyTranscriptBg>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedAgyTranscriptBg>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn strip_outer_quotes(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    }
}

/// Strip leading `Created At:` / `Completed At:` metadata lines emitted on AGY `GENERIC` tool
/// result entries so pattern matching checks the actual tool output body rather than arbitrary
/// text inside a `read_file` or `run_command` output.
fn strip_agy_generic_headers(content: &str) -> &str {
    let mut rest = content;
    loop {
        let trimmed = rest.trim_start_matches(['\r', '\n']);
        if trimmed.starts_with("Created At:") || trimmed.starts_with("Completed At:") {
            match trimmed.find('\n') {
                Some(pos) => rest = &trimmed[pos + 1..],
                None => return "",
            }
        } else {
            return trimmed;
        }
    }
}

fn extract_send_message_recipient(body: &str) -> Option<String> {
    let rest = body
        .strip_prefix("Message sent to \"")
        .or_else(|| body.strip_prefix("Message sent to '"))?;
    let end = rest.find(['"', '\''])?;
    let id = rest[..end].trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn extract_task_description(body: &str) -> Option<String> {
    for line in body.lines() {
        if let Some(after) = line.trim_start().strip_prefix("Task Description:") {
            let desc = after.trim();
            if !desc.is_empty() {
                let mut out = String::new();
                for (i, ch) in desc.chars().enumerate() {
                    if i >= 120 {
                        out.push_str("...");
                        break;
                    }
                    out.push(ch);
                }
                return Some(out);
            }
        }
    }
    None
}

fn extract_string_list_arg(val: &Value) -> Vec<String> {
    if let Some(arr) = val.as_array() {
        return arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(strip_outer_quotes)
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if let Some(arr) = parsed.as_array() {
                return arr
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(strip_outer_quotes)
                    .filter(|x| !x.is_empty())
                    .collect();
            }
            if let Some(inner) = parsed.as_str() {
                let cleaned = inner.trim();
                if !cleaned.is_empty() {
                    return vec![cleaned.to_string()];
                }
            }
        }
        let cleaned = strip_outer_quotes(trimmed);
        if !cleaned.is_empty() {
            return vec![cleaned];
        }
    }
    Vec::new()
}

fn extract_json_string_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let rest = &text[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let after_quote = after.strip_prefix('"')?;
    let end = after_quote.find('"')?;
    let val = after_quote[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

fn extract_sender_ids(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = content;
    while let Some(pos) = rest.find("sender=") {
        let after = &rest[pos + "sender=".len()..];
        let token_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ']' | ',' | ';' | '"'))
            .unwrap_or(after.len());
        let id = after[..token_end].trim();
        if !id.is_empty() {
            out.push(id.to_string());
        }
        rest = &after[token_end..];
    }
    out
}

/// Inspect an AGY (`antigravity-cli`) `transcript.jsonl` to find active subagents launched via
/// `invoke_subagent` (or revived via `send_message`) and background tasks launched via
/// `run_command`/`run_workflow`/`schedule` that have not yet reported back via `<SYSTEM_MESSAGE>`
/// or been stopped by a kill/server restart.
pub fn inspect_agy_transcript_background_work(
    path: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> (Vec<AgentBackgroundShell>, Vec<AgentSubagentInfo>) {
    inspect_agy_transcript_background_work_with_liveness(path, now, false)
}

/// Same as [`inspect_agy_transcript_background_work`], with an optional flag indicating whether
/// the parent ACP process is actively running (which extends the silence bound for long tool calls
/// and quiet background tasks).
pub fn inspect_agy_transcript_background_work_with_liveness(
    path: &Path,
    now: chrono::DateTime<chrono::Utc>,
    live_process_active: bool,
) -> (Vec<AgentBackgroundShell>, Vec<AgentSubagentInfo>) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (Vec::new(), Vec::new());
    };
    let len = meta.len();
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

    let sys_gen_dir = path
        .parent() // logs
        .and_then(|p| p.parent()); // .system_generated
    let parent_cid_dir = sys_gen_dir.and_then(|p| p.parent()); // <cid>
    let parent_cid = parent_cid_dir
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str());
    let brain_dir = parent_cid_dir.and_then(|p| p.parent()); // brain

    let (raw_shells, raw_subs) = if let Some(hit) = agy_transcript_bg_cache()
        .lock()
        .ok()
        .and_then(|g| g.get(path).filter(|e| e.len == len && e.mtime == mtime).cloned())
    {
        (hit.shells, hit.subagents)
    } else {
        let Ok(mut f) = std::fs::File::open(path) else {
            return (Vec::new(), Vec::new());
        };
        const TAIL_BYTES: u64 = 4 * 1024 * 1024;
        let tail_text = if len > TAIL_BYTES {
            let _ = f.seek(SeekFrom::Start(len - TAIL_BYTES));
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            let s = String::from_utf8_lossy(&buf);
            match s.find('\n') {
                Some(pos) => s[pos + 1..].to_string(),
                None => s.into_owned(),
            }
        } else {
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        };

        let mut pending_roles: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let mut known_roles: HashMap<String, String> = HashMap::new();
        let mut active_subs: Vec<AgentSubagentInfo> = Vec::new();
        let mut active_tasks: Vec<(AgentBackgroundShell, Option<String>)> = Vec::new();

        for line in tail_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let entry_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            let created_at = v
                .get("created_at")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());

            if entry_type == "PLANNER_RESPONSE" {
                if let Some(calls) = v.get("tool_calls").and_then(|x| x.as_array()) {
                    for tc in calls {
                        let name = tc.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        if name == "invoke_subagent" {
                            let role = tc
                                .get("args")
                                .and_then(|a| {
                                    a.get("Role")
                                        .or_else(|| a.get("role"))
                                        .or_else(|| a.get("TypeName"))
                                })
                                .and_then(|x| x.as_str())
                                .map(strip_outer_quotes)
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "Subagent".to_string());
                            pending_roles.push_back(role);
                        } else if name == "manage_subagents" {
                            let action = tc
                                .get("args")
                                .and_then(|a| a.get("Action").or_else(|| a.get("action")))
                                .and_then(|x| x.as_str())
                                .map(strip_outer_quotes)
                                .unwrap_or_default();
                            if action == "kill_all" {
                                active_subs.clear();
                            } else if action == "kill" {
                                if let Some(ids_val) = tc.get("args").and_then(|a| {
                                    a.get("ConversationIds")
                                        .or_else(|| a.get("conversation_ids"))
                                }) {
                                    let killed = extract_string_list_arg(ids_val);
                                    if !killed.is_empty() {
                                        active_subs.retain(|s| !killed.contains(&s.id));
                                    }
                                }
                            }
                        } else if name == "manage_task" {
                            let action = tc
                                .get("args")
                                .and_then(|a| a.get("Action").or_else(|| a.get("action")))
                                .and_then(|x| x.as_str())
                                .map(strip_outer_quotes)
                                .unwrap_or_default();
                            if action == "kill" {
                                if let Some(tid) = tc
                                    .get("args")
                                    .and_then(|a| a.get("TaskId").or_else(|| a.get("task_id")))
                                    .and_then(|x| x.as_str())
                                    .map(strip_outer_quotes)
                                    .filter(|s| !s.is_empty())
                                {
                                    let tid_short = tid.rsplit('/').next().unwrap_or(&tid);
                                    active_tasks.retain(|(t, _)| {
                                        t.id != tid && t.id.rsplit('/').next() != Some(tid_short)
                                    });
                                }
                            }
                        }
                    }
                }
                continue;
            }

            let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
            if content.is_empty() {
                continue;
            }

            if entry_type == "GENERIC" {
                let body = strip_agy_generic_headers(content);
                if body.starts_with("Created the following subagent:") {
                    if let Some(sub_cid) = extract_json_string_field(body, "conversationId") {
                        let role = pending_roles
                            .pop_front()
                            .or_else(|| known_roles.get(&sub_cid).cloned())
                            .unwrap_or_else(|| "Subagent".to_string());
                        known_roles.insert(sub_cid.clone(), role.clone());
                        if let Some(existing) = active_subs.iter_mut().find(|s| s.id == sub_cid) {
                            existing.name = role;
                            existing.updated_at = created_at.clone();
                        } else {
                            active_subs.push(AgentSubagentInfo {
                                id: sub_cid,
                                name: role,
                                kind: "agy:subagent".to_string(),
                                status: "running".to_string(),
                                summary: Some("Running in background".to_string()),
                                updated_at: created_at.clone(),
                                last_stop_reason: None,
                                outstanding: false,
                            });
                        }
                    }
                } else if let Some(sub_cid) = extract_send_message_recipient(body) {
                    if parent_cid != Some(sub_cid.as_str()) {
                        if let Some(existing) = active_subs.iter_mut().find(|s| s.id == sub_cid) {
                            existing.updated_at = created_at.clone();
                        } else {
                            let role = known_roles
                                .get(&sub_cid)
                                .cloned()
                                .unwrap_or_else(|| "Subagent".to_string());
                            active_subs.push(AgentSubagentInfo {
                                id: sub_cid,
                                name: role,
                                kind: "agy:subagent".to_string(),
                                status: "running".to_string(),
                                summary: Some("Running in background".to_string()),
                                updated_at: created_at.clone(),
                                last_stop_reason: None,
                                outstanding: false,
                            });
                        }
                    }
                } else if let Some(after) =
                    body.strip_prefix("Tool is running as a background task with task id:")
                {
                    let tid = after
                        .trim_start()
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_matches(|c: char| matches!(c, '"' | '\'' | '.' | ','));
                    if !tid.is_empty() && !active_tasks.iter().any(|(t, _)| t.id == tid) {
                        let short_id = tid.rsplit('/').next().unwrap_or(tid);
                        let command = extract_task_description(body)
                            .unwrap_or_else(|| format!("Background task ({short_id})"));
                        active_tasks.push((
                            AgentBackgroundShell {
                                id: tid.to_string(),
                                pid: 0,
                                command,
                                status: "running".to_string(),
                                tmux_window: Some("agy-task".to_string()),
                                output_preview: None,
                            },
                            created_at.clone(),
                        ));
                    }
                }
            } else if entry_type == "SYSTEM_MESSAGE" {
                if content.contains("All your subagents and background tasks have been stopped") {
                    active_subs.clear();
                    active_tasks.clear();
                } else {
                    for sender in extract_sender_ids(content) {
                        let sender_short = sender.rsplit('/').next().unwrap_or(&sender);
                        active_subs.retain(|s| s.id != sender);
                        active_tasks.retain(|(t, _)| {
                            t.id != sender && t.id.rsplit('/').next() != Some(sender_short)
                        });
                    }
                }
            }
        }

        if let Ok(mut guard) = agy_transcript_bg_cache().lock() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(
                path.to_path_buf(),
                CachedAgyTranscriptBg {
                    len,
                    mtime,
                    shells: active_tasks.clone(),
                    subagents: active_subs.clone(),
                },
            );
        }
        (active_tasks, active_subs)
    };

    let silence_limit_secs = if live_process_active {
        LIVE_ACP_BACKGROUND_SILENCE_LIMIT_SECS
    } else {
        SUBAGENT_SILENCE_LIMIT_SECS
    };

    // Enforce liveness/staleness bounds on cached active entries using sibling subagent transcript
    // mtime (when present) or launch timestamp, so an abandoned subagent/task never pins a session
    // in `WaitingOnSubagents` forever.
    let mut live_subs = Vec::new();
    for mut sa in raw_subs {
        let mut last_ts = sa
            .updated_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc));
        if let Some(bd) = brain_dir {
            let sub_t = bd
                .join(&sa.id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if let Ok(sub_meta) = std::fs::metadata(&sub_t) {
                if let Ok(sub_mtime) = sub_meta.modified() {
                    let dt = chrono::DateTime::<chrono::Utc>::from(sub_mtime);
                    if last_ts.map(|prev| dt > prev).unwrap_or(true) {
                        last_ts = Some(dt);
                        sa.updated_at = Some(dt.to_rfc3339());
                    }
                }
            }
        }
        let fresh = last_ts
            .map(|ts| (now - ts).num_seconds() <= silence_limit_secs)
            .unwrap_or(false);
        if fresh {
            live_subs.push(sa);
        }
    }

    let parent_mtime_dt = chrono::DateTime::<chrono::Utc>::from(mtime);
    let mut live_shells = Vec::new();
    for (sh, launched_at) in raw_shells {
        let mut last_ts = launched_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc));
        let short_id = sh.id.rsplit('/').next().unwrap_or(&sh.id);
        let mut task_log_candidates: Vec<PathBuf> = Vec::new();
        if crate::net_security::validate_conversation_id(short_id).is_ok() {
            if let Some(sg) = sys_gen_dir {
                task_log_candidates.push(sg.join("tasks").join(format!("{short_id}.log")));
            }
            if let (Some(bd), Some((task_cid, _))) = (brain_dir, sh.id.split_once('/')) {
                if crate::net_security::validate_conversation_id(task_cid).is_ok() {
                    let alt = bd
                        .join(task_cid)
                        .join(".system_generated")
                        .join("tasks")
                        .join(format!("{short_id}.log"));
                    if !task_log_candidates.contains(&alt) {
                        task_log_candidates.push(alt);
                    }
                }
            }
        }
        for log_path in task_log_candidates {
            if let Ok(log_meta) = std::fs::metadata(&log_path) {
                if let Ok(log_mtime) = log_meta.modified() {
                    let dt = chrono::DateTime::<chrono::Utc>::from(log_mtime);
                    if last_ts.map(|prev| dt > prev).unwrap_or(true) {
                        last_ts = Some(dt);
                    }
                }
            }
        }
        let effective_ts = last_ts.unwrap_or(parent_mtime_dt);
        if (now - effective_ts).num_seconds() <= silence_limit_secs {
            live_shells.push(sh);
        }
    }

    (live_shells, live_subs)
}

pub async fn collect_agent_background_activity(
    state: &AppState,
    agent_id: &str,
) -> AgentBackgroundActivity {
    let mut activity = AgentBackgroundActivity {
        agent_id: agent_id.to_string(),
        shells: Vec::new(),
        subagents: Vec::new(),
        active_count: 0,
    };

    let Ok(spec) = state.store.get_agent_session(agent_id) else {
        return activity;
    };
    let sess_name = tmux_session_name(agent_id, spec.clawtree_session.as_deref());
    let exact_sess = format!("={sess_name}");
    let exec_target = spec.execution_target;
    let exec_distro = spec.execution_distro.as_deref();

    // 1. Inspect metrodeck-pty or legacy tmux panes and walk `/proc/<pid>/task/*/children`
    //    for active background shells. Skipped for native ACP sessions (step 1b walks ACP pid).
    if spec.transport != metrodeck_protocol::AgentTransport::Acp {
    let mut handled_by_pty = false;
    if is_session_in_pty(&sess_name, exec_target).await {
        if let Some(info) = crate::pty_backend::PtyPool::global()
            .session_info(&sess_name)
            .await
        {
            if let Some(pty_pid) = info.pid.filter(|p| *p > 0) {
                handled_by_pty = true;
                let mut seen_pids: HashSet<u32> = HashSet::new();
                let mut descendants = Vec::new();
                let mut visited = HashSet::new();
                crate::recovery::collect_descendant_pids(pty_pid, 6, &mut visited, &mut descendants);
                let triples: Vec<(u32, u32, String)> = descendants
                    .iter()
                    .filter(|p| **p != pty_pid)
                    .filter_map(|p| {
                        let (cmd, _) = read_proc_command(*p)?;
                        Some((*p, read_proc_ppid(*p).unwrap_or(pty_pid), cmd))
                    })
                    .collect();
                for pid in select_background_job_pids(&triples) {
                    if !seen_pids.insert(pid) {
                        continue;
                    }
                    let Some((cmd, status)) = read_proc_command(pid) else {
                        continue;
                    };
                    activity.shells.push(AgentBackgroundShell {
                        id: format!("pid-{pid}"),
                        pid,
                        command: cmd,
                        status,
                        tmux_window: Some("0:pty".to_string()),
                        output_preview: None,
                    });
                }
            }
        }
    }
    if !handled_by_pty {
    let mut list_panes_cmd = tmux_command_for(exec_target, exec_distro);
    list_panes_cmd.args([
        "list-panes",
        "-s",
        "-t",
        &exact_sess,
        "-F",
        "#{window_index}:#{window_name}\t#{pane_pid}\t#{pane_current_command}",
    ]);
    if let Ok(out) = run_tmux_output_with_timeout(&mut list_panes_cmd, TMUX_READ_TIMEOUT).await
    {
        if out.status.success() {
            let mut seen_pids: HashSet<u32> = HashSet::new();
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.split('\t');
                let Some(win_label) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Some(pane_pid) = parts.next().and_then(|s| s.trim().parse::<u32>().ok()) else {
                    continue;
                };
                let pane_cmd = parts.next().map(str::trim).unwrap_or("");
                let win_idx = win_label.split(':').next().unwrap_or("0");
                let is_extra_window = win_idx != "0";

                let output_preview = if is_extra_window {
                    let target_win = format!("={sess_name}:{win_idx}");
                    let mut cap_cmd = tmux_command_for(exec_target, exec_distro);
                    cap_cmd.args(["capture-pane", "-p", "-S", "-10", "-t", &target_win]);
                    run_tmux_output_with_timeout(&mut cap_cmd, TMUX_READ_TIMEOUT)
                        .await
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| {
                            let raw = String::from_utf8_lossy(&o.stdout);
                            let tail: Vec<&str> = raw
                                .lines()
                                .map(str::trim_end)
                                .filter(|l| !l.trim().is_empty())
                                .rev()
                                .take(5)
                                .collect();
                            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
                        })
                        .filter(|s| !s.is_empty())
                } else {
                    None
                };

                let mut descendants = Vec::new();
                let mut visited = HashSet::new();
                crate::recovery::collect_descendant_pids(pane_pid, 6, &mut visited, &mut descendants);

                let mut added_for_pane = 0usize;
                // One row per job, not per process: a job's own children are its business.
                let triples: Vec<(u32, u32, String)> = descendants
                    .iter()
                    .filter(|p| **p != pane_pid)
                    .filter_map(|p| {
                        let (cmd, _) = read_proc_command(*p)?;
                        Some((*p, read_proc_ppid(*p).unwrap_or(pane_pid), cmd))
                    })
                    .collect();
                for pid in select_background_job_pids(&triples) {
                    if !seen_pids.insert(pid) {
                        continue;
                    }
                    let Some((cmd, status)) = read_proc_command(pid) else {
                        continue;
                    };
                    activity.shells.push(AgentBackgroundShell {
                        id: format!("pid-{pid}"),
                        pid,
                        command: cmd,
                        status,
                        tmux_window: Some(win_label.to_string()),
                        output_preview: output_preview.clone(),
                    });
                    added_for_pane += 1;
                }

                if is_extra_window && added_for_pane == 0 && seen_pids.insert(pane_pid) {
                    let (cmd, status) = read_proc_command(pane_pid)
                        .unwrap_or_else(|| (pane_cmd.to_string(), "running".to_string()));
                    if !cmd.is_empty() {
                        activity.shells.push(AgentBackgroundShell {
                            id: format!("pane-{pane_pid}"),
                            pid: pane_pid,
                            command: cmd,
                            status,
                            tmux_window: Some(win_label.to_string()),
                            output_preview,
                        });
                    }
                }
            }
        }
    }
    }
    }

    // 1b. Walk the live ACP child's descendants.
    //
    // Step 1 starts from tmux pane pids, and an ACP session has no pane — so without this, a
    // shell an ACP agent left running in the background is invisible and the session reports
    // itself done. Walking the child works because it persists across turns: it is started
    // lazily on the first prompt and exits only on failure, a timeout recycle, or close, so
    // anything it launched is still its descendant after the turn ends.
    //
    // The same `is_primary_agent_or_mcp_process` filter applies, or the agent itself and its MCP
    // servers would each count as background work the session is waiting on.
    let acp_child_pid = state.acp.child_pid(agent_id).await;
    if let Some(child_pid) = acp_child_pid {
        let mut descendants = Vec::new();
        let mut visited = HashSet::new();
        crate::recovery::collect_descendant_pids(child_pid, 6, &mut visited, &mut descendants);
        let mut seen: HashSet<u32> = activity
            .shells
            .iter()
            .map(|s| s.pid)
            .chain(std::iter::once(child_pid))
            .collect();
        let triples: Vec<(u32, u32, String)> = descendants
            .iter()
            .filter(|p| **p != child_pid)
            .filter_map(|p| {
                let (cmd, _) = read_proc_command(*p)?;
                Some((*p, read_proc_ppid(*p).unwrap_or(child_pid), cmd))
            })
            .collect();
        for pid in select_background_job_pids(&triples) {
            if !seen.insert(pid) {
                continue;
            }
            let Some((cmd, status)) = read_proc_command(pid) else {
                continue;
            };
            activity.shells.push(AgentBackgroundShell {
                id: format!("pid-{pid}"),
                pid,
                command: cmd,
                status,
                tmux_window: None,
                output_preview: None,
            });
        }
    }

    // Resolve conversation ID from persisted spec, falling back to the live ACP handle so
    // turn-1 subagents/tasks are detected even before `conversation_id` syncs to SQLite.
    // Security (RUN-R7-L1): Validate `conversation_id` as a strict single path segment before
    // joining it into Claude subagent or AGY brain paths.
    let effective_cid = match spec
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
    {
        Some(cid) => Some(cid),
        None => state.acp.session_id(agent_id).await,
    }
    .filter(|cid| crate::net_security::validate_conversation_id(cid).is_ok());

    // 2. Scan Claude `<CLAUDE_CONFIG_DIR>/projects/<slug>/<cid>/subagents/*.jsonl` on the blocking
    //    pool (with per-file `(len, mtime)` caching inside `inspect_claude_subagent_jsonl`) so
    //    large subagent histories never stall Tokio async workers. Includes `<HOME>/.claude`
    //    fallback when the integration sets `HOME` rather than `CLAUDE_CONFIG_DIR`.
    if spec.runtime == AgentRuntime::Claude {
        if let Some(cid) = effective_cid.clone() {
            let mut claude_dirs: Vec<PathBuf> = Vec::new();
            let resolved_env = state.integrations.resolve_local_exec_env_for_target(
                &spec.runtime,
                spec.integration_id.as_deref(),
                exec_target,
            );
            let mut push_unique = |p: PathBuf| {
                if !claude_dirs.contains(&p) {
                    claude_dirs.push(p);
                }
            };
            match resolved_env {
                Ok((int_id, env_map)) => {
                    if let Some(dir) = env_map.get("CLAUDE_CONFIG_DIR").filter(|s| !s.trim().is_empty()) {
                        push_unique(PathBuf::from(dir.trim()));
                    } else {
                        if let Some(home) = env_map.get("HOME").filter(|s| !s.trim().is_empty()) {
                            push_unique(PathBuf::from(home.trim()).join(".claude"));
                        }
                        if int_id == "host-native" {
                            if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
                                if !dir.trim().is_empty() {
                                    push_unique(PathBuf::from(dir.trim()));
                                }
                            }
                            if let Some(home) = std::env::var("HOME")
                                .ok()
                                .or_else(|| std::env::var("USERPROFILE").ok())
                            {
                                if !home.trim().is_empty() {
                                    push_unique(PathBuf::from(home.trim()).join(".claude"));
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
                        if !dir.trim().is_empty() {
                            push_unique(PathBuf::from(dir.trim()));
                        }
                    }
                    if let Some(home) = std::env::var("HOME")
                        .ok()
                        .or_else(|| std::env::var("USERPROFILE").ok())
                    {
                        if !home.trim().is_empty() {
                            push_unique(PathBuf::from(home.trim()).join(".claude"));
                        }
                    }
                }
            }
            if !claude_dirs.is_empty() {
                let scanned = tokio::task::spawn_blocking(move || {
                    let mut found = Vec::new();
                    let mut seen_subagent_ids: HashSet<String> = HashSet::new();
                    for cdir in claude_dirs {
                        let projects_dir = cdir.join("projects");
                        let Ok(projs) = std::fs::read_dir(&projects_dir) else {
                            continue;
                        };
                        for proj in projs.flatten() {
                            let sub_dir = proj.path().join(&cid).join("subagents");
                            if !sub_dir.is_dir() {
                                continue;
                            }
                            let Ok(files) = std::fs::read_dir(&sub_dir) else {
                                continue;
                            };
                            for f in files.flatten() {
                                let p = f.path();
                                if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                                    continue;
                                }
                                if let Some(info) = inspect_claude_subagent_jsonl(&p) {
                                    if seen_subagent_ids.insert(info.id.clone()) {
                                        found.push(info);
                                    }
                                }
                            }
                        }
                    }
                    found
                })
                .await
                .unwrap_or_default();
                activity.subagents.extend(scanned);
            }
        }
    }

    // 2a. Scan AGY (`antigravity-cli`) `brain/<cid>/.system_generated/logs/transcript.jsonl` for
    //     active subagents (`invoke_subagent` / `send_message`) and background tasks
    //     (`run_command`/`run_workflow`/`schedule`) that have not yet reported back — essential
    //     for ACP sessions which have no tmux dock.
    if spec.runtime == AgentRuntime::Agy {
        if let Some(cid) = effective_cid {
            let mut agy_homes: Vec<PathBuf> = Vec::new();
            let mut push_home = |p: PathBuf| {
                if !agy_homes.contains(&p) {
                    agy_homes.push(p);
                }
            };
            if let Ok((_, env_map)) = state.integrations.resolve_local_exec_env_for_target(
                &spec.runtime,
                spec.integration_id.as_deref(),
                exec_target,
            ) {
                if let Some(h) = env_map.get("HOME").filter(|s| !s.trim().is_empty()) {
                    push_home(PathBuf::from(h.trim()));
                }
            }
            if let Some(host_home) = std::env::var("HOME")
                .ok()
                .or_else(|| std::env::var("USERPROFILE").ok())
                .filter(|s| !s.trim().is_empty())
            {
                push_home(PathBuf::from(host_home.trim()));
            }
            if !agy_homes.is_empty() {
                let now = chrono::Utc::now();
                let live_process_active = acp_child_pid.is_some();
                let (agy_shells, agy_subs) = tokio::task::spawn_blocking(move || {
                    for home in agy_homes {
                        let tpath = home
                            .join(".gemini")
                            .join("antigravity-cli")
                            .join("brain")
                            .join(&cid)
                            .join(".system_generated")
                            .join("logs")
                            .join("transcript.jsonl");
                        if tpath.is_file() {
                            return inspect_agy_transcript_background_work_with_liveness(
                                &tpath,
                                now,
                                live_process_active,
                            );
                        }
                    }
                    (Vec::new(), Vec::new())
                })
                .await
                .unwrap_or_default();
                for sh in agy_shells {
                    if !activity.shells.iter().any(|existing| existing.id == sh.id) {
                        activity.shells.push(sh);
                    }
                }
                for sa in agy_subs {
                    if !activity.subagents.iter().any(|existing| existing.id == sa.id) {
                        activity.subagents.push(sa);
                    }
                }
            }
        }
    }

    // 2b. Inspect live TUI bottom dock (AGY / Claude) for active background shells, tasks, timers,
    //     and subagents that run inside the CLI daemon rather than as direct child PIDs of tmux.
    if spec.transport != metrodeck_protocol::AgentTransport::Acp
        && matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude)
    {
        if let Ok(pane) = capture_pane_plain_for(&sess_name, exec_target, exec_distro).await {
            let (dock_shells, dock_subs, _) = parse_tui_background_dock(&pane);
            if activity.shells.is_empty() {
                for sh in dock_shells {
                    activity.shells.push(sh);
                }
            } else {
                // Only add dock tasks not already represented by a live OS process shell
                for sh in dock_shells {
                    if !sh.id.starts_with("tui-task-hidden-") {
                        activity.shells.push(sh);
                    }
                }
            }
            for sub in dock_subs {
                activity.subagents.push(sub);
            }
            // If Claude Code's pane signals in-flight background agents (e.g. `✳ Waiting for N
            // background agents to finish`, `◯ general-purpose`, or `● Agent(...) ⎿ Running…`)
            // without a matching JSONL/dock entry yet, surface a live subagent entry so `/background`
            // agrees with `engine.rs` and never demotes `waiting_on_subagents` back to `idle`.
            if !activity.subagents.iter().any(|s| s.status == "running")
                && pane_has_running_subagents(&pane)
            {
                activity.subagents.push(AgentSubagentInfo {
                    id: "tui-pane-subagent".to_string(),
                    name: "Background subagent".to_string(),
                    kind: "tui:subagent".to_string(),
                    status: "running".to_string(),
                    summary: Some("Running in background".to_string()),
                    updated_at: Some(chrono::Utc::now().to_rfc3339()),
                    last_stop_reason: None,
                    outstanding: false,
                });
            }
        }
    }

    // 3. Include child worker `AgentSessionSpec`s spawned by this agent / project.
    let child_parent_ids: HashSet<String> = state
        .store
        .list_entities(Some("agent"))
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.parent_id.as_deref() == Some(agent_id))
        .map(|e| e.id)
        .collect();
    let is_orchestrator = spec.role.eq_ignore_ascii_case("orchestrator");
    if let Ok(all_sessions) = state.store.list_agent_sessions() {
        for other in all_sessions {
            if other.entity_id == spec.entity_id {
                continue;
            }
            let is_child = child_parent_ids.contains(&other.entity_id)
                || (is_orchestrator
                    && spec.project_id.is_some()
                    && other.project_id == spec.project_id
                    && !other.role.eq_ignore_ascii_case("orchestrator"));
            if !is_child {
                continue;
            }
            let status = match other.status {
                EntityStatus::Working
                | EntityStatus::WaitingOnSubagents
                | EntityStatus::Provisioning => "running",
                EntityStatus::NeedsInput => "needs_input",
                EntityStatus::Stopped => "stopped",
                EntityStatus::Error | EntityStatus::Degraded => "error",
                _ => "idle",
            };
            activity.subagents.push(AgentSubagentInfo {
                id: other.entity_id.clone(),
                name: if other.name.trim().is_empty() {
                    other.entity_id.clone()
                } else {
                    other.name.clone()
                },
                kind: format!("worker:{}", other.runtime.default_command()),
                status: status.to_string(),
                summary: Some(other.role.clone()),
                updated_at: Some(other.updated_at.to_rfc3339()),
                // A spawned worker's liveness is its own session status, not a transcript fact.
                last_stop_reason: None,
                // Stamped once the whole snapshot is assembled, below.
                outstanding: false,
            });
        }
    }

    // Strict on purpose: this count gates whether a session reports `WaitingOnSubagents`, so a
    // subagent that finished moments ago or was abandoned days ago must not hold it open. The
    // per-row `status` stays lenient for the panel that lists them.
    stamp_outstanding_background_work(&mut activity, chrono::Utc::now());

    activity
}

#[derive(Debug, Deserialize)]
pub struct TmuxWsQuery {
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
}

fn default_cols() -> u16 {
    120
}
fn default_rows() -> u16 {
    36
}

/// Default WebSocket Ping keepalive cadence for `/tmux/ws` (overridable via `AE_TMUX_WS_PING_MS`
/// for tests or aggressive NAT environments; clamped to >= 50ms).
pub fn tmux_ws_ping_interval() -> Duration {
    if let Ok(raw) = std::env::var("AE_TMUX_WS_PING_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            return Duration::from_millis(ms.max(50));
        }
    }
    Duration::from_secs(15)
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientControl {
    Resize { cols: u16, rows: u16 },
    Input { data: String },
    Refresh {
        #[serde(default)]
        cols: Option<u16>,
        #[serde(default)]
        rows: Option<u16>,
    },
}

/// `POST /api/v1/agents/{id}/tmux/ensure`
/// A peer that no longer has the session answers "not found": report that as 404 "session
/// ended" so clients stop retrying, instead of a generic 502 that looks like a connection fault.
fn peer_ensure_error(e: String) -> (StatusCode, Json<Value>) {
    if e.to_ascii_lowercase().contains("not found: agent session") {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "ended": true, "error": format!("session ended: {e}") })),
        );
    }
    (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e })))
}

pub async fn api_tmux_ensure(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let mut val = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/tmux/ensure"),
            None,
        )
        .await
        .map_err(peer_ensure_error)?;
        if let Some(obj) = val.as_object_mut() {
            // Security (TRM-R8-H1): Never expose raw peer credentials (`peer_auth_token`) or
            // internal peer URLs (`peer_base_url`) in API JSON; clients relay through this daemon.
            obj.remove("peer_auth_token");
            obj.remove("peer_base_url");
            obj.insert("peer_infra_id".into(), Value::String(peer.infra_id.clone()));
        }
        return Ok(Json(val));
    }
    match ensure_tmux_session_detailed(&state, &id).await {
        Ok(res) => Ok(Json(json!({
            "ok": true,
            "agent_id": id,
            "tmux_session": res.session_name,
            "execution_target": res.execution_target,
            "created": res.created,
            "recovered": res.recovered,
            "conversation_id": res.conversation_id,
            "resume_source": res.resume_source,
            "mode": res.mode,
            "attach_command": res.attach_command,
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

/// `GET /api/v1/agents/{id}/tmux/capture` — grab current visible pane snapshot (ANSI or plain).
pub async fn api_tmux_capture(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let val = crate::peer_federation::proxy_peer_get(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/tmux/capture"),
        )
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))))?;
        return Ok(Json(val));
    }
    let spec = state.store.get_agent_session(&id).ok();
    let exec_target = spec
        .as_ref()
        .map(|s| s.execution_target)
        .unwrap_or(SessionExecutionTarget::Native);
    let exec_distro = spec.as_ref().and_then(|s| s.execution_distro.as_deref());

    let (session_name, _) = ensure_tmux_session(&state, &id)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;

    if is_session_in_pty(&session_name, exec_target).await {
        let content = crate::pty_backend::PtyPool::global()
            .capture_plain(&session_name)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
        return Ok(Json(json!({
            "ok": true,
            "tmux_session": session_name,
            "backend": "metrodeck-pty",
            "content": content,
        })));
    }

    let mut cap_cmd = tmux_command_for(exec_target, exec_distro);
    cap_cmd.args(["capture-pane", "-p", "-S", "-200", "-t", &session_name]);
    let out = run_tmux_output_with_timeout(&mut cap_cmd, TMUX_READ_TIMEOUT)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;

    Ok(Json(json!({
        "ok": out.status.success(),
        "tmux_session": session_name,
        "content": String::from_utf8_lossy(&out.stdout),
    })))
}

#[derive(Debug, Deserialize)]
pub struct TmuxSendBody {
    pub keys: String,
    #[serde(default = "default_true")]
    pub enter: bool,
    #[serde(default)]
    pub bracketed_paste: bool,
}

fn default_true() -> bool {
    true
}

/// `POST /api/v1/agents/{id}/tmux/send` — send keystrokes/prompt into the tmux pane.
pub async fn api_tmux_send(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TmuxSendBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = json!({
            "keys": body.keys,
            "enter": body.enter,
            "bracketed_paste": body.bracketed_paste,
        });
        let val = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/tmux/send"),
            Some(&payload),
        )
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))))?;
        return Ok(Json(val));
    }
    let spec = state.store.get_agent_session(&id).ok();
    let exec_target = spec
        .as_ref()
        .map(|s| s.execution_target)
        .unwrap_or(SessionExecutionTarget::Native);
    let exec_distro = spec.as_ref().and_then(|s| s.execution_distro.as_deref());

    let (session_name, _) = ensure_tmux_session(&state, &id)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;

    let exact_target = exact_tmux_pane_target(&session_name);
    let was_pasted = deliver_text_to_tmux_opts_for(
        &exact_target,
        &body.keys,
        body.bracketed_paste,
        exec_target,
        exec_distro,
    )
    .await
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
    if body.enter {
        tokio::time::sleep(std::time::Duration::from_millis(if was_pasted { 350 } else { 100 })).await;
        let _ = send_enter_key_for(&exact_target, exec_target, exec_distro).await;
        let _ = state.store.update_entity_status(&id, EntityStatus::Working);
        if let Some(mut s) = spec.clone() {
            s.status = EntityStatus::Working;
            s.updated_at = chrono::Utc::now();
            let _ = state.store.upsert_agent_session(s);
        }
    }

    Ok(Json(json!({
        "ok": true,
        "tmux_session": session_name,
    })))
}

/// `GET /api/v1/agents/{id}/tmux/ws` — live interactive WebSocket PTY attached to `tmux`.
pub async fn api_tmux_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TmuxWsQuery>,
    oidc: Option<Extension<crate::auth::VerifiedOidcIdentity>>,
    verified_op: Option<Extension<crate::auth::VerifiedOperatorAuth>>,
) -> impl IntoResponse {
    if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
        && verified_op.is_none()
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "verified authentication is required for tmux WebSocket"
            })),
        )
            .into_response();
    }
    let auth_identity = oidc.map(|e| e.0);
    let pairing_hash = if auth_identity.is_none()
        && state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
    {
        crate::auth::current_pairing_token_hash(&state)
    } else {
        None
    };
    ws.max_message_size(crate::net_security::PEER_WS_MAX_MESSAGE_BYTES)
        .max_frame_size(crate::net_security::PEER_WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| {
            handle_tmux_ws(socket, state, id, q.cols, q.rows, auth_identity, pairing_hash)
        })
        .into_response()
}

async fn handle_tmux_ws(
    mut socket: WebSocket,
    state: AppState,
    agent_id: String,
    cols: u16,
    rows: u16,
    auth_identity: Option<crate::auth::VerifiedOidcIdentity>,
    pairing_hash: Option<String>,
) {
    if !crate::auth::is_ws_identity_active(
        &state,
        auth_identity.as_ref(),
        pairing_hash.as_deref(),
    ) {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    // A session that lives on another machine: relay its terminal through this daemon. Clients
    // (the desktop web view in particular) then only ever open a WebSocket to the daemon they are
    // connected to, which works even where the OS blocks the web view from reaching LAN/Tailscale
    // addresses directly or from sending plaintext `ws://` off-host.
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &agent_id).await {
        relay_remote_tmux_ws(
            socket,
            state,
            peer,
            agent_id,
            cols,
            rows,
            auth_identity,
            pairing_hash,
        )
        .await;
        return;
    }
    let ensured = match ensure_tmux_session_detailed(&state, &agent_id).await {
        Ok(res) => res,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("\r\n\x1b[31m[tmux error]\x1b[0m {e}\r\n").into()))
                .await;
            return;
        }
    };
    let session_name = ensured.session_name.clone();
    let spec_distro = state
        .store
        .get_agent_session(&agent_id)
        .ok()
        .and_then(|s| s.execution_distro);

    // `ensure_tmux_session_detailed` already configured & cached tmux options (0 extra spawns here).
    configure_tmux_session_options(
        &session_name,
        ensured.execution_target,
        spec_distro.as_deref(),
        false,
    )
    .await;

    let mut cur_cols = cols.clamp(30, 400);
    let mut cur_rows = rows.clamp(10, 200);
    if is_session_in_pty(&session_name, ensured.execution_target).await {
        crate::pty_backend::PtyPool::global()
            .bridge_websocket(
                socket,
                &session_name,
                cur_cols,
                cur_rows,
                state,
                auth_identity,
                pairing_hash,
            )
            .await;
        return;
    }
    let pty_system = native_pty_system();
    let pair = match pty_system.openpty(PtySize {
        rows: cur_rows,
        cols: cur_cols,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(p) => p,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("\r\n\x1b[31m[pty error]\x1b[0m {e}\r\n").into()))
                .await;
            return;
        }
    };

    let cmd = tmux_pty_attach_command(
        &session_name,
        ensured.execution_target,
        spec_distro.as_deref(),
    );

    let mut child = match pair.slave.spawn_command(cmd) {
        Ok(c) => c,
        Err(e) => {
            let _ = socket
                .send(Message::Text(
                    format!("\r\n\x1b[31m[tmux attach failed]\x1b[0m {e}\r\n").into(),
                ))
                .await;
            return;
        }
    };
    drop(pair.slave);

    let mut reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("\r\n[pty reader error] {e}\r\n").into()))
                .await;
            return;
        }
    };
    let mut writer = match pair.master.take_writer() {
        Ok(w) => w,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("\r\n[pty writer error] {e}\r\n").into()))
                .await;
            return;
        }
    };
    let master = pair.master;

    // Bounded channel (64 × 16 KiB = 1 MiB max queued per pane) applies kernel PTY backpressure
    // so runaway build output or slow Tailscale/mobile clients cannot grow daemon RAM unboundedly.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);

    // Blocking reader thread streaming PTY bytes -> async WebSocket
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let (mut ws_tx, mut ws_rx) = socket.split();

    // Send attach metadata immediately so the frontend never needs a racing POST /tmux/ensure.
    let meta_frame = json!({
        "type": "attached",
        "tmux_session": session_name,
        "execution_target": ensured.execution_target,
        "attach_command": ensured.attach_command,
        "recovered": ensured.recovered,
        "conversation_id": ensured.conversation_id,
        "resume_source": ensured.resume_source,
        "mode": ensured.mode,
    })
    .to_string();
    let _ = ws_tx.send(Message::Text(meta_frame.into())).await;

    // Coalesce bursty PTY chunks over a tiny 4ms window (up to 64 KiB) into a single WebSocket
    // binary frame so full-screen ANSI redraws paint atomically with far fewer frames on mobile,
    // while single-keystroke echo latency stays imperceptible (<4ms). Also emit periodic WebSocket
    // Ping frames so idle LAN/Tailscale/NAT connections stay warm and dead peers are detected.
    let ping_every = tmux_ws_ping_interval();
    let mut send_task = tokio::spawn(async move {
        let mut ping_ticker = tokio::time::interval(ping_every);
        ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping_ticker.tick().await; // consume immediate first tick
        loop {
            tokio::select! {
                _ = ping_ticker.tick() => {
                    if ws_tx.send(Message::Ping(b"ae-tmux".to_vec().into())).await.is_err() {
                        break;
                    }
                }
                maybe_chunk = out_rx.recv() => {
                    let Some(mut chunk) = maybe_chunk else {
                        break;
                    };
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(4);
                    while chunk.len() < 65536 {
                        match out_rx.try_recv() {
                            Ok(more) => chunk.extend_from_slice(&more),
                            Err(_) => {
                                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                                if remaining.is_zero() {
                                    break;
                                }
                                match tokio::time::timeout(remaining, out_rx.recv()).await {
                                    Ok(Some(more)) => chunk.extend_from_slice(&more),
                                    _ => break,
                                }
                            }
                        }
                    }
                    if ws_tx.send(Message::Binary(chunk.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = ws_tx.send(Message::Close(None)).await;
    });

    // Incoming WebSocket keystrokes & resize events -> PTY master.
    // Also exit cleanly if `send_task` finishes (e.g. `tmux attach-session` exited) so the UI
    // receives WebSocket close and can auto-recover instead of hanging on `[exited]`, AND
    // periodically re-verify auth expiry/revocation (TRM-R8-H2).
    let mut auth_check_interval =
        tokio::time::interval(crate::net_security::PEER_WS_AUTH_CHECK_INTERVAL);
    auth_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    auth_check_interval.tick().await;

    loop {
        tokio::select! {
            _ = &mut send_task => {
                break;
            }
            _ = auth_check_interval.tick() => {
                if !crate::auth::is_ws_identity_active(
                    &state,
                    auth_identity.as_ref(),
                    pairing_hash.as_deref(),
                ) {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };
                if matches!(msg, Message::Text(_) | Message::Binary(_))
                    && !crate::auth::is_ws_identity_active(
                        &state,
                        auth_identity.as_ref(),
                        pairing_hash.as_deref(),
                    )
                {
                    break;
                }
                match msg {
                    Message::Text(txt) => {
                        let s = txt.as_str();
                        if s.starts_with('{') {
                            if let Ok(ctrl) = serde_json::from_str::<WsClientControl>(s) {
                                match ctrl {
                                    WsClientControl::Resize { cols, rows } => {
                                        let next_cols = cols.clamp(30, 400);
                                        let next_rows = rows.clamp(10, 200);
                                        if next_cols != cur_cols || next_rows != cur_rows {
                                            cur_cols = next_cols;
                                            cur_rows = next_rows;
                                            let _ = master.resize(PtySize {
                                                rows: cur_rows,
                                                cols: cur_cols,
                                                pixel_width: 0,
                                                pixel_height: 0,
                                            });
                                        }
                                        continue;
                                    }
                                    WsClientControl::Input { data } => {
                                        record_live_ws_input(&session_name);
                                        let _ = writer.write_all(data.as_bytes());
                                        let _ = writer.flush();
                                        continue;
                                    }
                                    WsClientControl::Refresh { cols, rows } => {
                                        if let Some(c) = cols {
                                            cur_cols = c.clamp(30, 400);
                                        }
                                        if let Some(r) = rows {
                                            cur_rows = r.clamp(10, 200);
                                        }
                                        // Explicitly reclaim tmux window geometry for this active
                                        // client (e.g. desktop refocusing after a phone shrunk the
                                        // shared window), then nudge the PTY by 1 col so tmux + Ink
                                        // emit a clean full-width SIGWINCH redraw.
                                        let win_target = exact_tmux_pane_target(&session_name);
                                        let x_arg = cur_cols.to_string();
                                        let y_arg = cur_rows.to_string();
                                        let mut resize_cmd = tmux_command_for(
                                            ensured.execution_target,
                                            spec_distro.as_deref(),
                                        );
                                        resize_cmd.args([
                                            "resize-window",
                                            "-t",
                                            &win_target,
                                            "-x",
                                            &x_arg,
                                            "-y",
                                            &y_arg,
                                        ]);
                                        let _ = run_tmux_output_with_timeout(
                                            &mut resize_cmd,
                                            TMUX_READ_TIMEOUT,
                                        )
                                        .await;
                                        let nudge_cols = if cur_cols > 30 {
                                            cur_cols - 1
                                        } else {
                                            cur_cols + 1
                                        };
                                        let _ = master.resize(PtySize {
                                            rows: cur_rows,
                                            cols: nudge_cols,
                                            pixel_width: 0,
                                            pixel_height: 0,
                                        });
                                        tokio::time::sleep(std::time::Duration::from_millis(35)).await;
                                        let _ = master.resize(PtySize {
                                            rows: cur_rows,
                                            cols: cur_cols,
                                            pixel_width: 0,
                                            pixel_height: 0,
                                        });
                                        continue;
                                    }
                                }
                            }
                        }
                        record_live_ws_input(&session_name);
                        let _ = writer.write_all(s.as_bytes());
                        let _ = writer.flush();
                    }
                    Message::Binary(bin) => {
                        record_live_ws_input(&session_name);
                        let _ = writer.write_all(&bin);
                        let _ = writer.flush();
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    // Detach cleanly (killing the `tmux attach-session` client leaves the detached tmux session alive!)
    let _ = child.kill();
    send_task.abort();
}

#[cfg(test)]
mod mega_prompt_tests {
    use super::*;

    #[test]
    fn sanitize_paste_payload_normalizes_cr_and_strips_bracketed_paste_escapes() {
        let raw = "Part 1\r\nPart 2\rPart 3\x1b[201~injected\x1b[200~tail";
        let clean = sanitize_paste_payload(raw);
        assert_eq!(clean, "Part 1\nPart 2\nPart 3injectedtail");
        assert!(!clean.contains('\r'));
        assert!(!clean.contains("\x1b[201~"));
        assert!(!clean.contains("\x1b[200~"));
    }

    #[test]
    fn paste_initial_settle_ms_scales_and_caps_for_mega_prompts() {
        assert_eq!(paste_initial_settle_ms(100), 350);
        assert!(paste_initial_settle_ms(20_000) > paste_initial_settle_ms(100));
        assert_eq!(paste_initial_settle_ms(200_000), 1350);
    }

    #[test]
    fn pane_still_has_unsent_draft_ignores_submitted_paste_in_scrollback() {
        let submitted_pane = "\
❯ [Pasted text #1 +240 lines]
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
? for shortcuts";
        assert!(!pane_still_has_unsent_draft(
            submitted_pane,
            "Line 1\nLine 2\nLine 3"
        ));
    }

    #[test]
    fn pane_still_has_unsent_draft_detects_pasted_draft_inside_active_input_box() {
        let unsent_pane = "\
Previous assistant reply
────────────────────────────────────────────────────
❯ [Pasted text #1 +240 lines]
────────────────────────────────────────────────────
? for shortcuts";
        assert!(pane_still_has_unsent_draft(
            unsent_pane,
            "Line 1\nLine 2\nLine 3"
        ));
    }

    #[test]
    fn pane_still_has_unsent_draft_recognizes_agy_esc_to_cancel() {
        let agy_working_pane = "\
────────────────────────────────────────────────────
> [Pasted text #1 +120 lines]
────────────────────────────────────────────────────
esc to cancel            auto · Gemini";
        assert!(!pane_still_has_unsent_draft(
            agy_working_pane,
            "Line 1\nLine 2"
        ));
    }

    #[test]
    fn parse_tmux_pane_probe_rejects_empty_or_bystander_sessions() {
        assert_eq!(
            parse_tmux_pane_probe("ae-worker-1\t0\t4242\tclaude\n", "ae-worker-1"),
            Some((false, 4242, "claude".into()))
        );
        assert_eq!(
            parse_tmux_pane_probe("ae-worker-1\t1\t4242\tbash\n", "ae-worker-1"),
            Some((true, 4242, "bash".into()))
        );
        // tmux 3.2a empty probe output when target session is missing
        assert_eq!(parse_tmux_pane_probe("\t\t\t\n", "ae-worker-1"), None);
        assert_eq!(parse_tmux_pane_probe("", "ae-worker-1"), None);
        // Bystander session on the same tmux server must never match another agent's session
        assert_eq!(
            parse_tmux_pane_probe("hvctl-ci\t0\t1234\tsleep\n", "ae-worker-1"),
            None
        );
    }
}

#[cfg(test)]
mod background_process_filter_tests {
    use super::is_primary_agent_or_mcp_process;

    /// This filter decides what counts as background work the session is waiting on, and it is
    /// the whole reason walking the ACP child's process tree is useful rather than noise: the
    /// child's own descendants include the agent and its MCP servers, which are not work.
    ///
    /// Untested until now, and it became load-bearing when ACP started relying on it — the tmux
    /// path at least had a pane to cross-check against.
    #[test]
    fn the_agent_and_its_mcp_servers_are_not_background_work() {
        for cmd in [
            "claude --print --verbose --input-format=stream-json",
            "/usr/bin/claude",
            "agy",
            "codex",
            "tmux new-session -d",
            "/srv/devuser/auto-entity/bin/ae-daemon --mcp",
            "node /opt/node/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            "node /home/u/.local/share/claude-code/bin/x",
        ] {
            assert!(is_primary_agent_or_mcp_process(cmd), "should be excluded: {cmd}");
        }
    }

    /// The keyword half of the filter, which the binary-name half cannot reach.
    ///
    /// A wrapped launch keeps the agent or an MCP server out of the count even though the process
    /// is a shell: `/bin/sh -c "ae-daemon --mcp"` has `sh` as its binary. Live `/proc` shows this
    /// shape — an ACP child's descendants include a `bash -c source …` wrapper — and without the
    /// keywords each one would read as background work the session is waiting on.
    #[test]
    fn a_shell_wrapped_agent_or_mcp_server_is_still_excluded() {
        for cmd in [
            "/bin/sh -c ae-daemon --mcp",
            "/bin/bash -c exec ae-daemon --mcp --stdio",
            "/bin/bash -c node /opt/@anthropic-ai/claude-code/cli.js",
            "sh -c /home/u/.local/share/claude-code/bin/claude-wrapper",
            "/bin/bash -lc antigravity-cli --serve",
        ] {
            assert!(is_primary_agent_or_mcp_process(cmd), "should be excluded: {cmd}");
        }
    }

    #[test]
    fn an_ordinary_background_shell_is_counted() {
        // If any of these were filtered, walking the ACP child would find nothing and the fix
        // would silently be a no-op.
        for cmd in [
            "sleep 300",
            "cargo test --workspace",
            "npm run build",
            "/bin/bash -c ./scripts/long-job.sh",
            "python3 train.py",
            "git clone https://example.com/repo",
        ] {
            assert!(!is_primary_agent_or_mcp_process(cmd), "should be counted: {cmd}");
        }
    }

    #[test]
    fn a_bare_binary_name_is_matched_regardless_of_path() {
        assert!(is_primary_agent_or_mcp_process("/deep/nested/path/to/claude --flag"));
        assert!(!is_primary_agent_or_mcp_process("/deep/path/claude-helper --flag"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert!(is_primary_agent_or_mcp_process("/usr/bin/CLAUDE"));
        assert!(is_primary_agent_or_mcp_process("NODE /x/@ANTHROPIC-AI/CLAUDE-CODE/cli.js"));
    }

    #[test]
    fn an_empty_command_is_not_treated_as_the_agent() {
        // `read_proc_command` can hand back an empty string for a process that is exiting.
        assert!(!is_primary_agent_or_mcp_process(""));
        assert!(!is_primary_agent_or_mcp_process("   "));
    }
}

#[cfg(test)]
mod outstanding_background_tests {
    use super::{count_outstanding_background_work, subagent_is_outstanding};
    use metrodeck_protocol::{AgentBackgroundActivity, AgentBackgroundShell, AgentSubagentInfo};

    /// `active_count` gates whether a session reports `WaitingOnSubagents`, so each of these is a
    /// way of either missing a real wait or never letting one clear. Both failures were reachable
    /// before: ACP never asked the question at all, and the lenient `status` string would have
    /// answered it wrongly in two directions.
    fn now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    fn claude_subagent(status: &str, stop_reason: Option<&str>, written: &str) -> AgentSubagentInfo {
        AgentSubagentInfo {
            id: "agent-abc".into(),
            name: "Explore".into(),
            kind: "claude_subagent".into(),
            status: status.into(),
            summary: None,
            updated_at: Some(written.into()),
            last_stop_reason: stop_reason.map(str::to_string),
            // Stamped once the whole snapshot is assembled, below.
            outstanding: false,
        }
    }

    #[test]
    fn a_subagent_still_awaiting_a_tool_result_is_outstanding() {
        let info = claude_subagent("running", Some("tool_use"), "2026-12-10T11:59:50Z");
        assert!(subagent_is_outstanding(&info, now()));
    }

    #[test]
    fn a_just_finished_subagent_is_not_outstanding_despite_reading_as_running() {
        // The `status` string reports `running` for anything written in the last 15 seconds,
        // which is the right answer for the panel that lists these and the wrong one here: it
        // would hold the session open for 15s after every single subagent turn.
        let info = claude_subagent("running", Some("end_turn"), "2026-12-10T11:59:57Z");
        assert!(!subagent_is_outstanding(&info, now()));
    }

    #[test]
    fn a_subagent_abandoned_mid_tool_use_stops_counting_once_it_goes_quiet() {
        // Measured in the wild: one transcript whose last stop reason was `tool_use` had not been
        // written to for 120 hours and still reported `running`. Counting that forever pins the
        // session in `WaitingOnSubagents` with nothing able to clear it.
        let info = claude_subagent("running", Some("tool_use"), "2026-12-05T12:00:00Z");
        assert!(!subagent_is_outstanding(&info, now()));
    }

    #[test]
    fn silence_is_bounded_but_generous_enough_for_one_slow_tool_call() {
        let fresh = claude_subagent("running", Some("tool_use"), "2026-12-10T11:58:00Z");
        let stale = claude_subagent("running", Some("tool_use"), "2026-12-10T11:50:00Z");
        assert!(subagent_is_outstanding(&fresh, now()), "2 minutes quiet is still working");
        assert!(!subagent_is_outstanding(&stale, now()), "10 minutes quiet is gone");
    }

    #[test]
    fn a_transcript_row_with_no_timestamp_is_not_claimed_as_a_wait() {
        // Nothing could ever clear it.
        let mut info = claude_subagent("running", Some("tool_use"), "2026-12-10T11:59:59Z");
        info.updated_at = None;
        assert!(!subagent_is_outstanding(&info, now()));
        info.updated_at = Some("not-a-timestamp".into());
        assert!(!subagent_is_outstanding(&info, now()));
    }

    #[test]
    fn directly_observed_kinds_are_taken_at_their_word() {
        // A spawned worker carries its own reconciled session status, and a TUI dock row is on
        // screen as it is read. Neither is inferred from a file, so neither needs the rules above
        // — and applying them would have dropped the dock rows the tmux path depends on, since
        // those carry no timestamp.
        for kind in ["worker:claude", "agy:subagent", "claude_agent_dock"] {
            let mut running = claude_subagent("running", None, "2000-01-01T00:00:00Z");
            running.kind = kind.into();
            assert!(subagent_is_outstanding(&running, now()), "{kind} running");

            let mut done = running.clone();
            done.status = "idle".into();
            assert!(!subagent_is_outstanding(&done, now()), "{kind} idle");
        }
    }

    #[test]
    fn shells_count_on_their_own_status_because_proc_does_not_guess() {
        let activity = AgentBackgroundActivity {
            agent_id: "a1".into(),
            shells: vec![
                AgentBackgroundShell {
                    id: "pid-1".into(),
                    pid: 1,
                    command: "cargo test".into(),
                    status: "running".into(),
                    tmux_window: None,
                    output_preview: None,
                },
                AgentBackgroundShell {
                    id: "pid-2".into(),
                    pid: 2,
                    command: "done".into(),
                    status: "exited".into(),
                    tmux_window: None,
                    output_preview: None,
                },
            ],
            subagents: vec![claude_subagent("running", Some("end_turn"), "2026-12-10T11:59:57Z")],
            active_count: 0,
        };
        assert_eq!(
            count_outstanding_background_work(&activity, now()),
            1,
            "the live shell counts; the finished subagent does not"
        );
    }

    #[test]
    fn an_idle_session_counts_nothing() {
        let activity = AgentBackgroundActivity {
            agent_id: "a1".into(),
            shells: Vec::new(),
            subagents: Vec::new(),
            active_count: 0,
        };
        assert_eq!(count_outstanding_background_work(&activity, now()), 0);
    }
}

#[cfg(test)]
mod running_subagent_tests {
    use super::pane_has_running_subagents;

    /// Claude Code's agent dock: one `◯` row per agent still running under the bottom bar.
    #[test]
    fn dock_rows_under_the_bar_mean_agents_are_running() {
        let pane = "\
● Analysing the request…

╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts                              ← 2 agents
  ◯ general-purpose  Sleep 50s probe agent · since 1:12 AM
  ◯ general-purpose  Scan the repo · since 1:13 AM";
        assert!(pane_has_running_subagents(pane));
    }

    /// The bar's `/tasks` hint only appears while sub-agents are in flight.
    #[test]
    fn tasks_hint_in_the_bar_means_agents_are_running() {
        let pane = "\
● Working through it…
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts · /tasks to see subagents";
        assert!(pane_has_running_subagents(pane));
    }

    /// Background agents draw no bar hint at all — this line is their only signal, and it sits
    /// above the input box rather than below it.
    #[test]
    fn waiting_for_background_agents_line_counts() {
        let pane = "\
● Kicked off the migration.

✳ Waiting for 3 background agents to finish
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts";
        assert!(pane_has_running_subagents(pane));
    }

    /// A transcript `● Agent(…)` entry is only live while its result line still says `Running`.
    #[test]
    fn agent_tool_line_is_live_until_its_result_says_done() {
        let running = "\
● Agent(Checking PathService)
  ⎿  Running…
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯";
        assert!(pane_has_running_subagents(running));

        let done = "\
● Agent(Checking PathService)
  ⎿  Done (3 tool uses · 12.4k tokens · 48s)
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯";
        assert!(!pane_has_running_subagents(done));
    }

    /// `Running in the background` under a Bash tool is a backgrounded shell, not an agent —
    /// the parent tool line has to match too, which is why this must not trip the detector.
    #[test]
    fn backgrounded_bash_is_not_a_subagent() {
        let pane = "\
● Bash(npm run dev)
  ⎿  Running in the background (pid 4821)
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts";
        assert!(!pane_has_running_subagents(pane));
    }

    /// A plain finished turn sitting at the prompt must stay idle.
    #[test]
    fn idle_prompt_has_no_running_subagents() {
        let pane = "\
● Done — the build passes.

╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts                                    auto · Opus";
        assert!(!pane_has_running_subagents(pane));
    }

    /// Scrolled-up history must not resurrect a long-finished agent: the dock scan stops at the
    /// input box, and an old `Agent(…)` entry upstream already reads `Done`.
    #[test]
    fn scrolled_history_does_not_false_positive() {
        let pane = "\
● Agent(Earlier run)
  ⎿  Done (2 tool uses · 5.1k tokens · 9s)
● Then I fixed the test.
● And updated the docs.
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts";
        assert!(!pane_has_running_subagents(pane));
    }

    #[test]
    fn toml_basic_string_escapes_control_chars_and_managed_block_markers() {
        let malicious = "val\n# END METRODECK MANAGED MCPS\n[evil]\ncmd = \"pwn\"\x00";
        let encoded = super::toml_basic_string(malicious);
        assert!(!encoded.contains('\n'));
        assert!(!encoded.contains('\0'));
        assert!(!encoded.contains("# END METRODECK MANAGED MCPS"));
        // Must parse back as valid TOML string
        let doc: toml::Value = format!("k = {encoded}").parse().expect("valid TOML");
        assert_eq!(doc["k"].as_str().unwrap(), malicious);
    }

    #[test]
    fn parse_tui_background_dock_clamps_huge_counts_against_oom() {
        let hostile = "\
❯
999999999999 subagent(s) · 999999999999 background task(s) · 18446744073709551615 task(s)";
        let (shells, subagents, total_active) = super::parse_tui_background_dock(hostile);
        assert_eq!(shells.len(), 64);
        assert_eq!(subagents.len(), 64);
        assert_eq!(total_active, 128);
    }

    #[test]
    fn parse_tui_background_dock_handles_claude_expanded_drawer_shells_and_agy_singular_subagent() {
        let claude_drawer = "\
✻ Waiting for 3 background agents to finish
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 34 background tasks · ↓ to manage
  ● main
  ◯ general-purpose  Polling chain.log for job j2               1d 9h 51m · ↓ 297.2k tokens
  ◯ general-purpose  waiting on 7 shells, 2 subagents · Run the landing line · since Monday 5:51 PM
  ◯ general-purpose  waiting on 2 shells · Crew: run steps in your image · since Monday 6:38 PM
  ◯ general-purpose  waiting on 1 shell, 3 subagents · Use ore to develop ore itself · since Sunday 6:08 PM
  ◯ general-purpose  waiting on 1 shell, 2 subagents · Trial: ordinary git push · since Sunday 6:08 PM
  ↓ 14 more";
        let (shells, subagents, total_active) = super::parse_tui_background_dock(claude_drawer);
        assert_eq!(subagents.len(), 5);
        assert!(
            !shells.iter().any(|s| s.command.eq_ignore_ascii_case("main")),
            "Claude Code `● main` indicator must not be parsed as a background shell"
        );
        assert!(total_active >= 34, "expected >= 34 active tasks, got {total_active}");
        assert!(super::pane_has_running_subagents(claude_drawer));

        let claude_shells = "\
✻ Baked for 17s · done 12:55 AM · 2 shells still running
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 2 shells · ↓ to manage";
        let (shells2, subagents2, total2) = super::parse_tui_background_dock(claude_shells);
        assert_eq!(shells2.len(), 2);
        assert!(subagents2.is_empty());
        assert_eq!(total2, 2);

        let agy_singular = "\
──────────────────────────────────────────────────────────────────────────────
>
──────────────────────────────────────────────────────────────────────────────
  ● Agent(self: Tutorial UX Engineer) · Gemini Neon  Waiting for 1 background task · 7h3m33s
──────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    auto · Gemini Neon · high · 1 subagent · /agents";
        let (agy_shells, agy_subs, agy_total) = super::parse_tui_background_dock(agy_singular);
        assert!(
            agy_shells.is_empty(),
            "Agent row text `Waiting for 1 background task` must not be double-counted as a shell: {agy_shells:?}"
        );
        assert_eq!(agy_subs.len(), 1);
        assert_eq!(agy_total, 1);
    }

    #[test]
    fn redact_proc_command_masks_cli_secrets_and_url_credentials() {
        let raw = "curl --token ghp_secret123 --api-key=sk-live-999 --password s3cr3t --secret=topsecret https://alice:hunter2@git.example.com/org/repo.git OPENAI_API_KEY=sk-proj-xyz -H Authorization: Bearer tok_bearer_42 --verbose";
        let redacted = super::redact_proc_command(raw);
        for leaked in [
            "ghp_secret123",
            "sk-live-999",
            "s3cr3t",
            "topsecret",
            "hunter2",
            "sk-proj-xyz",
            "tok_bearer_42",
        ] {
            assert!(
                !redacted.contains(leaked),
                "secret '{leaked}' leaked in redacted command: {redacted}"
            );
        }
        assert!(redacted.contains("--token ***"));
        assert!(redacted.contains("--api-key=***"));
        assert!(redacted.contains("--password ***"));
        assert!(redacted.contains("--secret=***"));
        assert!(redacted.contains("https://alice:***@git.example.com/org/repo.git"));
        assert!(redacted.contains("OPENAI_API_KEY=***"));
        assert!(redacted.contains("Bearer ***"));
        assert!(redacted.contains("--verbose"));

        // Benign commands remain intact
        assert_eq!(
            super::redact_proc_command("cargo test --workspace -- --nocapture"),
            "cargo test --workspace -- --nocapture"
        );
    }

    #[test]
    fn redact_proc_command_masks_short_flags_and_non_bearer_headers() {
        let raw = "curl -u alice:pw123 --user bob:pw456 --user=carol:pw789 -H Authorization: Basic dXNlcjpwYXNz -H Authorization: Token tok_abc -H X-Api-Key: sk-header-99 -H Private-Token: glpat-priv-77 -H Cookie: sid=secret1; csrf=secret2 mysql -pMyDbPass redis-cli -a RedisSecret";
        let redacted = super::redact_proc_command(raw);
        for leaked in [
            "pw123",
            "pw456",
            "pw789",
            "dXNlcjpwYXNz",
            "tok_abc",
            "sk-header-99",
            "glpat-priv-77",
            "secret1",
            "secret2",
            "MyDbPass",
            "RedisSecret",
        ] {
            assert!(
                !redacted.contains(leaked),
                "secret '{leaked}' leaked in redacted command: {redacted}"
            );
        }
        assert!(redacted.contains("-u ***"));
        assert!(redacted.contains("--user ***"));
        assert!(redacted.contains("--user=***"));
        assert!(redacted.contains("Authorization: Basic ***"));
        assert!(redacted.contains("Authorization: Token ***"));
        assert!(redacted.contains("X-Api-Key: ***"));
        assert!(redacted.contains("Private-Token: ***"));
        assert!(redacted.contains("Cookie: *** ***"));
        assert!(redacted.contains("-p***"));
        assert!(redacted.contains("-a ***"));

        // Inline header without space (`X-Api-Key:sk-inline`) is also masked
        let inline = super::redact_proc_command("curl -H X-Api-Key:sk-inline -H Private-Token:glpat-inline");
        assert!(!inline.contains("sk-inline"));
        assert!(!inline.contains("glpat-inline"));
        assert!(inline.contains("X-Api-Key:***"));
        assert!(inline.contains("Private-Token:***"));
    }
}

#[cfg(test)]
mod agy_workspace_trust_tests {
    use super::agy_workspace_dirs;

    /// AGY parks on "Do you trust the contents of this project?" until every one of its workspace
    /// directories is trusted, and MetroDeck always hands it a second one with
    /// `--add-dir <uploads>` so agents can read attached images. Seeding only the working
    /// directory left that second one unseeded, which blocked the session before it ever read a
    /// prompt. Confirmed from the CLI's own log:
    ///
    /// ```text
    /// Creating CLI server backend: workspaceDirs=[/srv/... /srv/.../uploads]
    /// ```
    #[test]
    fn the_uploads_directory_is_seeded_alongside_the_working_directory() {
        let dirs = agy_workspace_dirs(Some("/ws/project"), Some("/ae/uploads"));
        assert_eq!(dirs, vec!["/ws/project".to_string(), "/ae/uploads".to_string()]);
    }

    #[test]
    fn either_directory_alone_still_gets_seeded() {
        // A session with no uploads root configured, and the reverse — neither should drop the
        // other on the floor.
        assert_eq!(
            agy_workspace_dirs(Some("/ws/project"), None),
            vec!["/ws/project".to_string()]
        );
        assert_eq!(
            agy_workspace_dirs(None, Some("/ae/uploads")),
            vec!["/ae/uploads".to_string()]
        );
    }

    #[test]
    fn the_same_directory_twice_is_trusted_once() {
        // An agent whose working directory IS the uploads root would otherwise add a duplicate
        // entry to the settings file on every single spawn.
        let dirs = agy_workspace_dirs(Some("/ae/uploads"), Some("/ae/uploads"));
        assert_eq!(dirs, vec!["/ae/uploads".to_string()]);
    }

    #[test]
    fn blank_paths_are_dropped_rather_than_trusted() {
        // An empty entry in `trustedWorkspaces` is at best noise and at worst a path that matches
        // something unintended.
        assert!(agy_workspace_dirs(Some(""), Some("   ")).is_empty());
        assert!(agy_workspace_dirs(None, None).is_empty());
        assert_eq!(
            agy_workspace_dirs(Some("  "), Some("/ae/uploads")),
            vec!["/ae/uploads".to_string()]
        );
    }

    #[test]
    fn surrounding_whitespace_is_trimmed_so_the_path_matches() {
        // The CLI compares these against real paths; a stray space means a silent non-match and
        // the trust prompt comes back with no clue why.
        assert_eq!(
            agy_workspace_dirs(Some(" /ws/project "), None),
            vec!["/ws/project".to_string()]
        );
    }
}

#[cfg(test)]
mod pane_acceptance_tests {
    use super::pane_can_accept_agent_prompt;
    use metrodeck_protocol::AgentRuntime;

    /// Whether a pane is allowed to receive an agent prompt at all.
    ///
    /// `ensure_tmux_session` only runs its crashed-to-shell rebuild on the branch where the
    /// provider's isolated env resolves; a session with no signed-in provider skips the check and
    /// is reported "live". Pasting there runs the user's message as a shell command — on this host
    /// 95 of 108 live panes were sitting at a bare shell, so this is the common state, not an edge.
    #[test]
    fn a_bare_shell_with_no_agent_process_cannot_accept_a_prompt() {
        for shell in ["bash", "sh", "zsh", "-bash", "/bin/bash"] {
            assert!(
                !pane_can_accept_agent_prompt(&AgentRuntime::Claude, shell, false),
                "pasted into `{shell}`"
            );
        }
    }

    #[test]
    fn a_shell_with_the_agent_running_underneath_is_fine() {
        // The CLI is a child of the pane's shell, so a shell foreground command on its own proves
        // nothing. Refusing here would break every healthy session.
        assert!(pane_can_accept_agent_prompt(&AgentRuntime::Claude, "bash", true));
    }

    #[test]
    fn a_pane_running_the_agent_in_the_foreground_is_fine() {
        for cmd in ["claude", "agy", "node", "codex"] {
            assert!(
                pane_can_accept_agent_prompt(&AgentRuntime::Claude, cmd, false),
                "rejected `{cmd}`"
            );
        }
    }

    #[test]
    fn shell_sessions_are_always_allowed() {
        // A `Custom` session is a shell on purpose; its pane command is supposed to be a shell.
        assert!(pane_can_accept_agent_prompt(
            &AgentRuntime::Custom("shell".into()),
            "bash",
            false
        ));
    }

    #[test]
    fn every_agent_runtime_is_guarded() {
        // Adding a runtime must not quietly opt out of the check.
        for runtime in [AgentRuntime::Claude, AgentRuntime::Agy, AgentRuntime::Codex] {
            assert!(
                !pane_can_accept_agent_prompt(&runtime, "bash", false),
                "{runtime:?} was allowed to paste into a bare shell"
            );
        }
    }
}

#[cfg(test)]
mod prompt_delivery_tests {
    use super::{classify_prompt_delivery, PromptDelivery};

    /// The reported bug: "the first message after a few minutes idle shows sent, but never ends up
    /// in the tmux chat."
    ///
    /// Its cause is a pane whose agent CLI has exited, leaving the tmux session alive at a bare
    /// shell. Sampled live on this host: 95 of 108 panes were sitting at one, every single sampled
    /// tail ending in a shell prompt. A shell swallows the pasted text and the trailing newline and
    /// prints a fresh prompt, so the resulting pane looks exactly like a clean submit — which is
    /// why the old "is the draft still in the input box?" check called it delivered.
    ///
    /// Real captures, trimmed from `tmux capture-pane -p` on this machine.
    const BARE_SHELL_PANE: &str = "\
[metrodeck tmux] No signed-in provider for `claude`. Log in under Configuration -> Integrations.
Connect claude under Configuration -> Integrations, or use this interactive shell directly.
devuser@labhost:/srv/devuser/auto-entity/tmp/wt-backend-worker-c9716e$";

    /// The same pane after a prompt was pasted into it and Enter pressed: bash ran it, complained,
    /// and drew a new prompt. No draft, no error, nothing resembling the message.
    const SHELL_ATE_THE_PROMPT: &str = "\
devuser@labhost:/srv/devuser/auto-entity$ can you refactor the queue supervisor
bash: can: command not found
devuser@labhost:/srv/devuser/auto-entity$";

    const CLAUDE_IDLE_PANE: &str = "\
Previous assistant reply
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
? for shortcuts";

    const CLAUDE_WORKING_PANE: &str = "\
✳ Thinking…
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
esc to interrupt";

    const CLAUDE_DRAFT_PANE: &str = "\
Previous assistant reply
────────────────────────────────────────────────────
❯ [Pasted text #1 +240 lines]
────────────────────────────────────────────────────
? for shortcuts";

    #[test]
    fn a_bare_shell_that_ate_the_prompt_is_never_reported_as_sent() {
        // THE regression. This pane previously classified as "submitted" because no draft remained,
        // and the daemon acked a prompt that had been run as a shell command.
        assert_eq!(
            classify_prompt_delivery(SHELL_ATE_THE_PROMPT, "can you refactor the queue supervisor", true),
            PromptDelivery::NeverArrived
        );
    }

    #[test]
    fn an_idle_bare_shell_is_never_reported_as_sent() {
        // The state a session sits in for minutes before the first prompt arrives.
        assert_eq!(
            classify_prompt_delivery(BARE_SHELL_PANE, "hello", true),
            PromptDelivery::NeverArrived
        );
    }

    #[test]
    fn a_live_agent_tui_with_no_draft_counts_as_submitted() {
        // The ordinary success path, which must not regress into a false failure: reporting a
        // delivered prompt as lost would strand it and invite a duplicate send.
        assert_eq!(
            classify_prompt_delivery(CLAUDE_IDLE_PANE, "ship it", true),
            PromptDelivery::Submitted
        );
    }

    #[test]
    fn a_working_agent_counts_as_submitted() {
        assert_eq!(
            classify_prompt_delivery(CLAUDE_WORKING_PANE, "ship it", true),
            PromptDelivery::Submitted
        );
    }

    #[test]
    fn a_draft_still_in_the_input_box_asks_for_another_enter() {
        // The case the retry loop exists for, unchanged.
        assert_eq!(
            classify_prompt_delivery(CLAUDE_DRAFT_PANE, "Line 1\nLine 2\nLine 3", true),
            PromptDelivery::DraftUnsent
        );
    }

    #[test]
    fn mid_turn_outranks_an_echo_of_the_prompt_in_scrollback() {
        // A long prompt stays visible in scrollback while the agent works on it; that is acceptance,
        // not an unsent draft, and it must not trigger a second Enter mid-turn.
        let pane = "\
❯ refactor the queue supervisor
────────────────────────────────────────────────────
❯ refactor the queue supervisor
────────────────────────────────────────────────────
esc to interrupt";
        assert_eq!(
            classify_prompt_delivery(pane, "refactor the queue supervisor", true),
            PromptDelivery::Submitted
        );
    }

    #[test]
    fn a_shell_session_is_allowed_to_be_a_shell() {
        // `Custom` runtime sessions are plain shells on purpose — a shell prompt is the intended
        // destination there, so the same pane must not be called a delivery failure.
        for pane in [BARE_SHELL_PANE, SHELL_ATE_THE_PROMPT] {
            assert_ne!(
                classify_prompt_delivery(pane, "ls -la", false),
                PromptDelivery::NeverArrived,
                "a shell session's own pane must never be called a delivery failure"
            );
        }
    }

    #[test]
    fn an_empty_pane_is_not_a_delivery() {
        // A pane captured before the CLI has drawn anything has no TUI and no draft. Claiming
        // delivery here is the same silent loss by a different route.
        assert_eq!(
            classify_prompt_delivery("", "hello", true),
            PromptDelivery::NeverArrived
        );
        assert_eq!(
            classify_prompt_delivery("   \n  \n", "hello", true),
            PromptDelivery::NeverArrived
        );
    }

    #[test]
    fn a_tui_without_visible_rules_still_counts_as_one() {
        // The guard must not rest on box-drawing rules alone. A pane captured mid-redraw, or one
        // too narrow to draw its box, still shows its affordances — and calling that "no TUI"
        // would report a perfectly delivered prompt as lost, strand it, and invite a duplicate.
        let no_rules = "Here is the previous reply\n? for shortcuts";
        assert_eq!(
            classify_prompt_delivery(no_rules, "ship it", true),
            PromptDelivery::Submitted
        );
    }

    #[test]
    fn agy_panes_are_recognised_as_agent_tuis() {
        // AGY draws `>` rather than `❯`, and 8 live panes on this host run it. Treating its idle
        // pane as "no TUI" would turn every successful AGY send into a reported failure.
        let agy_idle = "\
Previous reply
────────────────────────────────────────────────────
> 
────────────────────────────────────────────────────
esc to cancel            auto · Gemini";
        assert_eq!(
            classify_prompt_delivery(agy_idle, "ship it", true),
            PromptDelivery::Submitted
        );
    }

    #[test]
    fn unsent_draft_is_not_masked_by_words_working_running_or_thinking_in_prose() {
        // Regression: previously `pane_shows_active_turn_lines` matched raw English words
        // `"working"`, `"running"`, and `"thinking"` anywhere in the last 14 lines, so an unsent
        // draft stayed stuck in the tmux input box whenever recent prose or the prompt itself
        // mentioned those words — forcing the user to open tmux and press Enter manually.
        let pane = "\
The daemon is running fine and I finished working on the sync loop.
────────────────────────────────────────────────────
> I was thinking about why this is not working
────────────────────────────────────────────────────
? for shortcuts                                          auto · Gemini 4 Neon · high";
        assert_eq!(
            classify_prompt_delivery(
                pane,
                "I was thinking about why this is not working",
                true
            ),
            PromptDelivery::DraftUnsent
        );
    }

    #[test]
    fn detects_new_agy_executor_busy_rejection_including_wrapped_lines_and_scroll_off() {
        use super::{
            count_executor_busy_rejections, is_tmux_executor_busy_error,
            pane_shows_new_executor_busy_rejection, TMUX_EXECUTOR_BUSY_PREFIX,
        };

        let clean_before = "\
Previous assistant reply
────────────────────────────────────────────────────
> 
────────────────────────────────────────────────────
? for shortcuts";
        let single_line_after = "\
Previous assistant reply
Failed to send message: executor has not processed the previous input yet
────────────────────────────────────────────────────
> 
────────────────────────────────────────────────────
? for shortcuts";

        assert_eq!(count_executor_busy_rejections(clean_before), 0);
        assert_eq!(count_executor_busy_rejections(single_line_after), 1);
        assert!(pane_shows_new_executor_busy_rejection(
            clean_before,
            single_line_after
        ));
        // Unchanged historical error in scrollback must NOT false-trigger.
        assert!(!pane_shows_new_executor_busy_rejection(
            single_line_after,
            single_line_after
        ));

        // Narrow 80-column pane where AGY wraps the rejection across two bordered lines.
        let wrapped_after = "\
│ Previous assistant reply
│ Failed to send message: executor has not
│ processed the previous input yet
────────────────────────────────────────
> 
────────────────────────────────────────";
        assert_eq!(count_executor_busy_rejections(wrapped_after), 1);
        assert!(pane_shows_new_executor_busy_rejection(
            clean_before,
            wrapped_after
        ));

        // A second rejection printed later in the same session still triggers.
        let two_rejections = format!(
            "{single_line_after}\nFailed to send message: executor has not processed the previous input yet"
        );
        assert_eq!(count_executor_busy_rejections(&two_rejections), 2);
        assert!(pane_shows_new_executor_busy_rejection(
            single_line_after,
            &two_rejections
        ));

        // Scroll-off edge case: an older rejection sat above the bottom 14 lines in `before`,
        // then scrolled off the top while a brand-new rejection appeared in the tail of `after`.
        let mut old_before_lines = vec![
            "Failed to send message: executor has not processed the previous input yet".to_string(),
        ];
        for i in 0..18 {
            old_before_lines.push(format!("reply line {i}"));
        }
        let scrolled_before = old_before_lines.join("\n");
        let mut new_after_lines: Vec<String> = old_before_lines[1..].to_vec();
        new_after_lines.push(
            "Failed to send message: executor has not processed the previous input yet".to_string(),
        );
        let scrolled_after = new_after_lines.join("\n");
        assert_eq!(count_executor_busy_rejections(&scrolled_before), 1);
        assert_eq!(count_executor_busy_rejections(&scrolled_after), 1);
        assert!(pane_shows_new_executor_busy_rejection(
            &scrolled_before,
            &scrolled_after
        ));

        assert!(is_tmux_executor_busy_error(&format!(
            "{TMUX_EXECUTOR_BUSY_PREFIX} executor busy"
        )));
        assert!(!is_tmux_executor_busy_error("tmux send-keys failed"));
    }

    #[test]
    fn parse_tmux_pane_probe_with_mode_extracts_copy_mode_flag() {
        use super::{parse_tmux_pane_probe_with_mode, TmuxPaneProbe};
        assert_eq!(
            parse_tmux_pane_probe_with_mode("ae-worker-1\t0\t4242\tagy\t1\n", "ae-worker-1"),
            Some(TmuxPaneProbe {
                is_dead: false,
                pid: 4242,
                cmd: "agy".into(),
                in_mode: true,
            })
        );
        assert_eq!(
            parse_tmux_pane_probe_with_mode("ae-worker-1\t0\t4242\tclaude\t0\n", "ae-worker-1"),
            Some(TmuxPaneProbe {
                is_dead: false,
                pid: 4242,
                cmd: "claude".into(),
                in_mode: false,
            })
        );
        assert_eq!(
            parse_tmux_pane_probe_with_mode("ae-worker-1\t0\t4242\tclaude\n", "ae-worker-1"),
            Some(TmuxPaneProbe {
                is_dead: false,
                pid: 4242,
                cmd: "claude".into(),
                in_mode: false,
            })
        );
    }
}

#[cfg(test)]
mod subagent_outstanding_stamp_tests {
    use super::*;

    /// The count in the pill and the rows in the panel must come from one verdict.
    ///
    /// The pill used to print `subagents.length` — every subagent ever seen this turn, finished
    /// ones included — so a session with one running agent and four done reported five. The
    /// `status` string cannot fix that on the client: for a transcript-derived subagent it means
    /// "written to recently", so one that finished seconds ago still reads `running`.
    fn claude_subagent(id: &str, stop_reason: Option<&str>, age_secs: i64) -> AgentSubagentInfo {
        AgentSubagentInfo {
            id: id.into(),
            name: format!("agent {id}"),
            kind: KIND_CLAUDE_SUBAGENT.to_string(),
            status: "running".into(),
            summary: None,
            updated_at: Some(
                (chrono::Utc::now() - chrono::Duration::seconds(age_secs)).to_rfc3339(),
            ),
            last_stop_reason: stop_reason.map(String::from),
            outstanding: false,
        }
    }

    fn shell(id: &str, status: &str) -> AgentBackgroundShell {
        AgentBackgroundShell {
            id: id.into(),
            command: format!("sleep 1 # {id}"),
            pid: 4242,
            status: status.into(),
            tmux_window: None,
            output_preview: None,
        }
    }

    #[test]
    fn a_finished_subagent_is_not_outstanding_even_while_its_status_says_running() {
        // The reported bug, at its source: `end_turn` is authoritative however fresh the file is.
        let done = claude_subagent("done-1", Some("end_turn"), 1);
        assert_eq!(done.status, "running");
        assert!(!subagent_is_outstanding(&done, chrono::Utc::now()));
    }

    #[test]
    fn a_live_subagent_is_outstanding() {
        let live = claude_subagent("live-1", Some("tool_use"), 2);
        assert!(subagent_is_outstanding(&live, chrono::Utc::now()));
    }

    #[test]
    fn the_count_matches_what_the_rows_say() {
        // One running among four finished. The pill said five; it must say one, and each row must
        // agree with that total or the panel contradicts the number that opened it.
        let now = chrono::Utc::now();
        let mut activity = AgentBackgroundActivity {
            agent_id: "agent-1".into(),
            shells: vec![
                shell("sh-live", "running"),
                shell("sh-done", "exited"),
            ],
            subagents: vec![
                claude_subagent("done-1", Some("end_turn"), 1),
                claude_subagent("done-2", Some("end_turn"), 5),
                claude_subagent("live-1", Some("tool_use"), 2),
                claude_subagent("done-3", Some("end_turn"), 30),
                claude_subagent("done-4", Some("end_turn"), 90),
            ],
            active_count: 0,
        };
        stamp_outstanding_background_work(&mut activity, now);

        assert_eq!(
            activity.active_count, 2,
            "the count still includes finished agents or exited shells"
        );
        assert_eq!(
            activity.subagents.iter().filter(|s| s.outstanding).count()
                + activity.shells.iter().filter(|s| s.status == "running").count(),
            activity.active_count,
            "rows and count disagree"
        );
        assert!(activity.subagents.iter().find(|s| s.id == "live-1").unwrap().outstanding);
        assert!(!activity.subagents.iter().find(|s| s.id == "done-1").unwrap().outstanding);
    }

    #[test]
    fn finished_subagents_are_still_reported_so_they_can_be_listed() {
        // They move into a sub-section of the panel rather than disappearing: knowing which
        // agents ran is useful, and dropping them would trade one wrong answer for another.
        let now = chrono::Utc::now();
        let mut activity = AgentBackgroundActivity {
            agent_id: "agent-1".into(),
            shells: vec![],
            subagents: vec![
                claude_subagent("done-1", Some("end_turn"), 1),
                claude_subagent("live-1", Some("tool_use"), 2),
            ],
            active_count: 0,
        };
        stamp_outstanding_background_work(&mut activity, now);
        assert_eq!(activity.subagents.len(), 2, "finished subagents were dropped");
    }

    #[test]
    fn a_non_claude_subagent_is_judged_on_its_own_status() {
        // Spawned worker sessions carry a reconciled status, which is observed rather than
        // inferred, so it is taken at its word.
        let mut worker = claude_subagent("worker-1", None, 1);
        worker.kind = "child_session".into();
        worker.status = "running".into();
        assert!(subagent_is_outstanding(&worker, chrono::Utc::now()));
        worker.status = "completed".into();
        assert!(!subagent_is_outstanding(&worker, chrono::Utc::now()));
    }
}

#[cfg(test)]
mod background_job_root_tests {
    use super::select_background_job_pids;

    /// One job is a tree, not a process.
    ///
    /// Taken from this session's own `/proc` while the pill claimed "2 background jobs": a single
    /// CI-watcher loop, which is a `bash` sleeping between polls, plus the MCP sidecar every
    /// session carries. Counting each live process answers a question nobody asked.
    const AGENT: u32 = 106265;

    fn tree() -> Vec<(u32, u32, String)> {
        vec![
            // The MCP sidecar: a permanent child of every session, never a job.
            (106385, AGENT, "/srv/devuser/auto-entity/bin/ae-daemon --mcp".into()),
            // One CI watcher…
            (3057168, AGENT, "/bin/bash -c gh pr view 195 ...".into()),
            // …and the sleep it is parked on between polls.
            (3057304, 3057168, "sleep 30".into()),
        ]
    }

    #[test]
    fn a_watcher_and_its_sleep_are_one_job() {
        // THE regression: this tree reported 2 (or 3) background jobs for one watcher.
        assert_eq!(select_background_job_pids(&tree()), vec![3057168]);
    }

    #[test]
    fn the_mcp_sidecar_is_never_a_job() {
        let roots = select_background_job_pids(&tree());
        assert!(!roots.contains(&106385), "the MCP sidecar was counted as work");
    }

    #[test]
    fn a_deep_build_tree_is_still_one_job() {
        // `npm run build` forks node, which forks workers. All one job.
        let procs = vec![
            (200, AGENT, "npm run build".into()),
            (201, 200, "node /usr/lib/node_modules/npm/bin/npm-cli.js".into()),
            (202, 201, "esbuild --bundle".into()),
            (203, 201, "esbuild --bundle".into()),
            (204, 203, "esbuild-worker".into()),
        ];
        assert_eq!(select_background_job_pids(&procs), vec![200]);
    }

    #[test]
    fn separate_jobs_are_still_counted_separately() {
        // The fix must not collapse genuinely distinct work into one.
        let procs = vec![
            (300, AGENT, "/bin/bash -c watcher one".into()),
            (301, 300, "sleep 30".into()),
            (400, AGENT, "/bin/bash -c watcher two".into()),
            (401, 400, "sleep 30".into()),
        ];
        assert_eq!(select_background_job_pids(&procs), vec![300, 400]);
    }

    #[test]
    fn a_shell_started_by_the_sidecar_is_its_own_job() {
        // The sidecar is skipped rather than claimed, so work it launches still surfaces instead
        // of being swallowed with it.
        let procs = vec![
            (106385, AGENT, "/path/ae-daemon --mcp".into()),
            (500, 106385, "/bin/bash -c long running thing".into()),
        ];
        assert_eq!(select_background_job_pids(&procs), vec![500]);
    }

    #[test]
    fn the_parent_pid_is_read_from_the_right_field() {
        use super::parse_proc_stat_ppid;
        // A real line, trimmed. Fields: pid (comm) state ppid ...
        assert_eq!(
            parse_proc_stat_ppid("3057304 (sleep) S 3057168 3057168 106265 0 -1 4194304 0 0"),
            Some(3057168)
        );
    }

    #[test]
    fn a_comm_containing_spaces_and_parens_does_not_shift_the_fields() {
        use super::parse_proc_stat_ppid;
        // `comm` is arbitrary, and counting from the first `(` or splitting on whitespace would
        // read the state character as a pid here.
        assert_eq!(
            parse_proc_stat_ppid("200 (my (weird) proc) S 42 200 106265 0 -1"),
            Some(42)
        );
    }

    #[test]
    fn a_malformed_stat_line_is_no_parent_rather_than_a_wrong_one() {
        use super::parse_proc_stat_ppid;
        for raw in ["", "nonsense", "123 (proc)", "123 (proc) S"] {
            assert_eq!(parse_proc_stat_ppid(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn the_parser_agrees_with_this_very_process() {
        use super::parse_proc_stat_ppid;
        // End-to-end against real `/proc`, so a correct parser pointed at the wrong field or file
        // still fails. Guarded because `/proc` is Linux-only.
        let pid = std::process::id();
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return;
        };
        let parsed = parse_proc_stat_ppid(&stat).expect("our own stat line must parse");
        let expected: u32 = std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("PPid:")?.trim().parse().ok())
            })
            .expect("PPid from /proc/<pid>/status");
        assert_eq!(parsed, expected);
    }

    #[test]
    fn an_empty_tree_is_no_jobs() {
        assert!(select_background_job_pids(&[]).is_empty());
    }

    #[test]
    fn only_sidecars_means_no_jobs() {
        // An idle ACP session: the agent and its MCP child, nothing else. The pill must not show.
        let procs = vec![(106385, AGENT, "/path/ae-daemon --mcp".into())];
        assert!(select_background_job_pids(&procs).is_empty());
    }
}

#[cfg(test)]
mod image_caption_tests {
    use super::{effective_image_caption, AGY_IMAGE_ONLY_CAPTION};
    use metrodeck_protocol::AgentRuntime;

    /// AGY will not submit a message that is only an image.
    ///
    /// The paste lands, Enter does nothing, and the prompt sits in the composer looking sent —
    /// the same silent non-delivery shape as a prompt typed into a dead shell. Claude and Codex
    /// accept an image on its own, so nothing is invented for them.
    #[test]
    fn an_image_sent_to_agy_with_no_caption_gets_one() {
        assert_eq!(
            effective_image_caption(&AgentRuntime::Agy, ""),
            AGY_IMAGE_ONLY_CAPTION
        );
    }

    #[test]
    fn a_whitespace_caption_counts_as_none() {
        // A stray newline from the composer must not pass for text AGY will accept.
        for raw in ["   ", "\n", "\t", " \n "] {
            assert_eq!(
                effective_image_caption(&AgentRuntime::Agy, raw),
                AGY_IMAGE_ONLY_CAPTION,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn a_real_caption_is_never_replaced() {
        // The whole point is to supply what is missing, never to edit what was written.
        let written = "what is wrong with this screenshot?";
        for runtime in [AgentRuntime::Agy, AgentRuntime::Claude, AgentRuntime::Codex] {
            assert_eq!(effective_image_caption(&runtime, written), written, "{runtime:?}");
        }
    }

    #[test]
    fn a_caption_keeps_its_own_leading_whitespace() {
        // Trimming decides whether a caption exists; it must not rewrite one that does, or a
        // pasted code block would come out reflowed.
        let written = "  indented line\n    more";
        assert_eq!(effective_image_caption(&AgentRuntime::Agy, written), written);
    }

    #[test]
    fn runtimes_that_accept_a_bare_image_are_left_alone() {
        // Claude turns a pasted path into `[Image #1]` on its own, and the Codex branch builds its
        // own payload. Inventing a caption for either would put words in the reader's mouth for
        // no reason.
        for runtime in [AgentRuntime::Claude, AgentRuntime::Codex] {
            assert_eq!(effective_image_caption(&runtime, ""), "", "{runtime:?}");
        }
        assert_eq!(
            effective_image_caption(&AgentRuntime::Custom("shell".into()), ""),
            ""
        );
    }

    #[test]
    fn the_stand_in_states_rather_than_instructs() {
        // The reader attached an image and said nothing. "Describe this" would steer a reply they
        // never asked for; this says only what is true and leaves the reading to the agent.
        let lower = AGY_IMAGE_ONLY_CAPTION.to_ascii_lowercase();
        assert!(!lower.is_empty(), "AGY needs some text or nothing submits");
        for instruction in ["describe", "explain", "what is", "analyze", "analyse", "tell me"] {
            assert!(
                !lower.contains(instruction),
                "stand-in caption instructs the agent: {AGY_IMAGE_ONLY_CAPTION:?}"
            );
        }
    }

    #[test]
    fn agy_transcript_background_work_tracks_subagents_and_tasks_through_completion() {
        let tmp = std::env::temp_dir().join(format!("mdt-agy-bg-{}", uuid::Uuid::new_v4()));
        let parent_cid = "11111111-1111-1111-1111-111111111111";
        let sub_cid = "22222222-2222-2222-2222-222222222222";
        let logs_dir = tmp
            .join("brain")
            .join(parent_cid)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let tpath = logs_dir.join("transcript.jsonl");

        let now = chrono::Utc::now();
        let ts = now.to_rfc3339();

        // 1. Subagent + background task launched; turn ended -> both must show as running!
        let lines = vec![
            serde_json::json!({
                "type": "PLANNER_RESPONSE",
                "created_at": ts,
                "tool_calls": [{
                    "name": "invoke_subagent",
                    "args": { "Role": "\"Data Pipeline Auditor\"", "TypeName": "\"research\"" }
                }]
            })
            .to_string(),
            serde_json::json!({
                "type": "GENERIC",
                "created_at": ts,
                "content": format!(
                    "Created the following subagent:\n{{\n  \"conversationId\": \"{sub_cid}\"\n}}"
                )
            })
            .to_string(),
            serde_json::json!({
                "type": "GENERIC",
                "created_at": ts,
                "content": format!("Tool is running as a background task with task id: {parent_cid}/task-42\n")
            })
            .to_string(),
        ];
        std::fs::write(&tpath, format!("{}\n", lines.join("\n"))).unwrap();

        let (shells, subs) = super::inspect_agy_transcript_background_work(&tpath, now);
        assert_eq!(subs.len(), 1, "active AGY subagent must be detected");
        assert_eq!(subs[0].id, sub_cid);
        assert_eq!(subs[0].name, "Data Pipeline Auditor");
        assert_eq!(subs[0].status, "running");
        assert_eq!(shells.len(), 1, "active AGY background task must be detected");
        assert_eq!(shells[0].id, format!("{parent_cid}/task-42"));

        // 2. Subagent finishes via SYSTEM_MESSAGE -> subagent clears while task remains active!
        let mut lines2 = lines.clone();
        lines2.push(
            serde_json::json!({
                "type": "SYSTEM_MESSAGE",
                "created_at": ts,
                "content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp={ts} sender={sub_cid} priority=MESSAGE_PRIORITY_HIGH content=Done\n</SYSTEM_MESSAGE>")
            })
            .to_string(),
        );
        std::fs::write(&tpath, format!("{}\n", lines2.join("\n"))).unwrap();
        let (shells2, subs2) = super::inspect_agy_transcript_background_work(&tpath, now);
        assert!(subs2.is_empty(), "completed AGY subagent must clear");
        assert_eq!(shells2.len(), 1, "unfinished background task must remain active");

        // 3. Server restart notice clears all remaining subagents & background tasks!
        let mut lines3 = lines2.clone();
        lines3.push(
            serde_json::json!({
                "type": "SYSTEM_MESSAGE",
                "created_at": ts,
                "content": "<SYSTEM_MESSAGE>\n[Message] sender=system content=[Notice] All your subagents and background tasks have been stopped due to server restart.\n</SYSTEM_MESSAGE>"
            })
            .to_string(),
        );
        std::fs::write(&tpath, format!("{}\n", lines3.join("\n"))).unwrap();
        let (shells3, subs3) = super::inspect_agy_transcript_background_work(&tpath, now);
        assert!(subs3.is_empty());
        assert!(shells3.is_empty(), "server restart stop notice must clear background tasks");

        // 4. Stale abandoned subagent past SUBAGENT_SILENCE_LIMIT_SECS expires automatically
        std::fs::write(&tpath, format!("{}\n", lines.join("\n"))).unwrap();
        let future = now + chrono::Duration::seconds(super::SUBAGENT_SILENCE_LIMIT_SECS + 60);
        let (shells_stale, subs_stale) = super::inspect_agy_transcript_background_work(&tpath, future);
        assert!(subs_stale.is_empty(), "stale AGY subagent must expire");
        assert!(shells_stale.is_empty(), "stale AGY background task must expire");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inspect_agy_transcript_handles_send_message_revival_kills_descriptions_and_task_logs() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-agy-bg-revival-test-{}",
            uuid::Uuid::new_v4()
        ));
        let parent_cid = "parent-revival-1111";
        let sub_a = "sub-alpha-2222";
        let sub_b = "sub-beta-3333";
        let sys_gen = tmp.join("brain").join(parent_cid).join(".system_generated");
        let logs_dir = sys_gen.join("logs");
        let tasks_dir = sys_gen.join("tasks");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let tpath = logs_dir.join("transcript.jsonl");

        let now = chrono::Utc::now();
        let ts = now.to_rfc3339();
        let old_ts = (now - chrono::Duration::seconds(super::SUBAGENT_SILENCE_LIMIT_SECS + 120))
            .to_rfc3339();

        let lines = vec![
            // Spawn two subagents
            serde_json::json!({
                "type": "PLANNER_RESPONSE",
                "created_at": old_ts,
                "tool_calls": [
                    { "name": "invoke_subagent", "args": { "Role": "\"Data Auditor\"", "TypeName": "\"research\"" } },
                    { "name": "invoke_subagent", "args": { "Role": "\"Patch Engineer\"", "TypeName": "\"self\"" } }
                ]
            })
            .to_string(),
            serde_json::json!({
                "type": "GENERIC",
                "created_at": old_ts,
                "content": format!("Created At: {old_ts}\nCompleted At: {old_ts}\nCreated the following subagent:\n{{\n  \"conversationId\": \"{sub_a}\"\n}}")
            })
            .to_string(),
            serde_json::json!({
                "type": "GENERIC",
                "created_at": old_ts,
                "content": format!("Created At: {old_ts}\nCompleted At: {old_ts}\nCreated the following subagent:\n{{\n  \"conversationId\": \"{sub_b}\"\n}}")
            })
            .to_string(),
            // Both subagents report back (done with turn 1)
            serde_json::json!({
                "type": "SYSTEM_MESSAGE",
                "created_at": old_ts,
                "content": format!("<SYSTEM_MESSAGE>\n[Message] sender={sub_a} content=Done 1\n</SYSTEM_MESSAGE>")
            })
            .to_string(),
            serde_json::json!({
                "type": "SYSTEM_MESSAGE",
                "created_at": old_ts,
                "content": format!("<SYSTEM_MESSAGE>\n[Message] sender={sub_b} content=Done 1\n</SYSTEM_MESSAGE>")
            })
            .to_string(),
            // Parent revives BOTH via send_message
            serde_json::json!({
                "type": "GENERIC",
                "created_at": ts,
                "content": format!("Created At: {ts}\nCompleted At: {ts}\nMessage sent to \"{sub_a}\".")
            })
            .to_string(),
            serde_json::json!({
                "type": "GENERIC",
                "created_at": ts,
                "content": format!("Created At: {ts}\nCompleted At: {ts}\nMessage sent to \"{sub_b}\".")
            })
            .to_string(),
            // Launch two background tasks with Task Description
            serde_json::json!({
                "type": "GENERIC",
                "created_at": old_ts,
                "content": format!("Created At: {old_ts}\nTool is running as a background task with task id: {parent_cid}/task-900\nTask Description: cargo test --workspace")
            })
            .to_string(),
            serde_json::json!({
                "type": "GENERIC",
                "created_at": ts,
                "content": format!("Created At: {ts}\nTool is running as a background task with task id: {parent_cid}/task-901\nTask Description: npm run build")
            })
            .to_string(),
            // Noise: a command output quoting subagent/task strings must NOT create phantom rows
            serde_json::json!({
                "type": "GENERIC",
                "created_at": ts,
                "content": format!("Created At: {ts}\nCompleted At: {ts}\nCommand exited with code 0.\n\nCommand output:\nCreated the following subagent:\n{{\"conversationId\": \"phantom-999\"}}\nTool is running as a background task with task id: {parent_cid}/task-phantom\n")
            })
            .to_string(),
            // Targeted kills: kill sub_b and task-901, leaving sub_a and task-900
            serde_json::json!({
                "type": "PLANNER_RESPONSE",
                "created_at": ts,
                "tool_calls": [
                    { "name": "manage_subagents", "args": { "Action": "\"kill\"", "ConversationIds": format!("[\"{sub_b}\"]") } },
                    { "name": "manage_task", "args": { "Action": "\"kill\"", "TaskId": format!("\"{parent_cid}/task-901\"") } }
                ]
            })
            .to_string(),
        ];
        std::fs::write(&tpath, format!("{}\n", lines.join("\n"))).unwrap();

        // Touch task-900's log right now so it stays live despite launching >180s ago
        std::fs::write(tasks_dir.join("task-900.log"), "running test suite...\n").unwrap();

        let (shells, subs) = super::inspect_agy_transcript_background_work(&tpath, now);
        assert_eq!(subs.len(), 1, "only revived sub_a should remain active: {subs:?}");
        assert_eq!(subs[0].id, sub_a);
        assert_eq!(
            subs[0].name, "Data Auditor",
            "send_message revival must preserve the original subagent role name"
        );

        assert_eq!(shells.len(), 1, "only task-900 should remain active: {shells:?}");
        assert_eq!(shells[0].id, format!("{parent_cid}/task-900"));
        assert_eq!(shells[0].command, "cargo test --workspace");

        // With live_process_active = true, a subagent quiet for 240s (>180s, <900s) stays visible,
        // while past LIVE_ACP_BACKGROUND_SILENCE_LIMIT_SECS it expires.
        let plus_240 = now + chrono::Duration::seconds(super::SUBAGENT_SILENCE_LIMIT_SECS + 60);
        let (_, subs_live) =
            super::inspect_agy_transcript_background_work_with_liveness(&tpath, plus_240, true);
        assert_eq!(
            subs_live.len(),
            1,
            "live ACP process must keep quiet subagent visible past 180s"
        );

        let plus_1000 = now
            + chrono::Duration::seconds(super::LIVE_ACP_BACKGROUND_SILENCE_LIMIT_SECS + 100);
        let (shells_expired, subs_expired) =
            super::inspect_agy_transcript_background_work_with_liveness(&tpath, plus_1000, true);
        assert!(subs_expired.is_empty(), "abandoned subagent must eventually expire");
        assert!(shells_expired.is_empty(), "abandoned task must eventually expire");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn finalize_prompt_delivery_returns_err_when_draft_remains_unsent() {
        use super::{finalize_prompt_delivery, is_tmux_executor_busy_error, PromptDelivery};

        assert!(finalize_prompt_delivery(PromptDelivery::Submitted, "mdt-test").is_ok());

        let draft_err = finalize_prompt_delivery(PromptDelivery::DraftUnsent, "mdt-test")
            .expect_err("DraftUnsent after all Enter retries must fail delivery");
        assert!(
            draft_err.contains("draft buffer") && draft_err.contains("mdt-test"),
            "unexpected DraftUnsent error: {draft_err}"
        );
        assert!(
            !is_tmux_executor_busy_error(&draft_err),
            "DraftUnsent must not be misclassified as executor_busy"
        );

        let busy_err = finalize_prompt_delivery(PromptDelivery::RejectedBusy, "mdt-test")
            .expect_err("RejectedBusy must fail delivery");
        assert!(is_tmux_executor_busy_error(&busy_err));

        let never_err = finalize_prompt_delivery(PromptDelivery::NeverArrived, "mdt-test")
            .expect_err("NeverArrived must fail delivery");
        assert!(never_err.contains("no agent CLI is running"));
    }

        #[test]
    fn peer_tmux_ws_url_maps_scheme_and_encodes_the_agent_id() {
        assert_eq!(
            super::peer_tmux_ws_url("http://100.86.10.5:8420/", "ore-4-abc", 120, 36),
            "ws://100.86.10.5:8420/api/v1/agents/ore-4-abc/tmux/ws?cols=120&rows=36"
        );
        assert_eq!(
            super::peer_tmux_ws_url("https://labhost.tailabc123.ts.net", "a b", 80, 24),
            "wss://labhost.tailabc123.ts.net/api/v1/agents/a%20b/tmux/ws?cols=80&rows=24"
        );
    }

    #[test]
    fn unit_tests_default_to_isolated_tmux_socket() {
        if std::env::var("AE_TMUX_SOCKET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .is_none()
        {
            let sock = super::tmux_socket_name().expect("unit tests must isolate tmux socket");
            assert!(
                sock.starts_with("metrodeck-test-"),
                "expected isolated metrodeck-test-* socket, got {sock}"
            );
        }
    }

    #[test]
    fn classify_pre_paste_input_box_ignores_clean_placeholders_shells_and_dialogs() {
        use super::{classify_pre_paste_input_box, PrePasteInputState};

        let claude_empty = "\
● Done!
────────────────────────────────────────
❯
────────────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        assert_eq!(
            classify_pre_paste_input_box(claude_empty, "Prompt 2", true),
            PrePasteInputState::Clean
        );

        let claude_placeholder = "\
● Done!
────────────────────────────────────────
❯ Try \"refactor auth.rs\"
────────────────────────────────────────
  ? for shortcuts";
        assert_eq!(
            classify_pre_paste_input_box(claude_placeholder, "Prompt 2", true),
            PrePasteInputState::Clean
        );

        let agy_placeholder = "\
────────────────────────────────────────
› Ask anything...
────────────────────────────────────────
  ? for shortcuts";
        assert_eq!(
            classify_pre_paste_input_box(agy_placeholder, "Prompt 2", true),
            PrePasteInputState::Clean
        );

        let claude_busy_empty_box = "\
✳ Thinking… (esc to interrupt)
────────────────────────────────────────
❯
────────────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        assert_eq!(
            classify_pre_paste_input_box(claude_busy_empty_box, "Prompt 2", true),
            PrePasteInputState::Clean
        );

        let borderless_with_prose = "\
Here is the summary of your changes.
❯
  ? for shortcuts";
        assert_eq!(
            classify_pre_paste_input_box(borderless_with_prose, "Prompt 2", true),
            PrePasteInputState::Clean
        );

        let permission_dialog = "\
Bash(cargo test)
Do you want to proceed?
────────────────────────────────────────
❯ 1. Yes
  2. Yes, and don't ask again
  3. No
────────────────────────────────────────
  Esc to cancel";
        assert_eq!(
            classify_pre_paste_input_box(permission_dialog, "Prompt 2", true),
            PrePasteInputState::Clean
        );

        // Non-TUI (`Custom`) shell panes should never be modified by the TUI draft guard.
        let shell_pane = "user@host:~/repo$ ls -la";
        assert_eq!(
            classify_pre_paste_input_box(shell_pane, "echo hi", false),
            PrePasteInputState::Clean
        );
    }

    #[test]
    fn classify_pre_paste_input_box_detects_restored_stale_draft_and_retry_match() {
        use super::{
            classify_pre_paste_input_box, draft_needs_multiline_clear,
            extract_non_empty_input_box_draft_lines, PrePasteInputState,
        };

        // Scenario 1: Claude Code interrupted Prompt 1 via Escape and restored Prompt 1 into `❯ `.
        // Sending Prompt 2 must detect `StaleOtherDraft` so Prompt 1 is cleared instead of
        // concatenating `<prompt 1><prompt 2>`.
        let restored_prompt_1 = "\
● Interrupted · What should Claude do instead?
────────────────────────────────────────
❯ Refactor the login handler in auth.rs
────────────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        assert_eq!(
            classify_pre_paste_input_box(
                restored_prompt_1,
                "Actually just fix the CSS padding",
                true
            ),
            PrePasteInputState::StaleOtherDraft
        );
        let single_draft = extract_non_empty_input_box_draft_lines(restored_prompt_1);
        assert_eq!(single_draft, vec!["Refactor the login handler in auth.rs"]);
        assert!(!draft_needs_multiline_clear(&single_draft));

        // Scenario 2: Same prompt is already sitting in `❯ ` from a `DraftUnsent` retry.
        // Must detect `TargetPromptAlreadyDrafted` so we press Enter without pasting a duplicate.
        assert_eq!(
            classify_pre_paste_input_box(
                restored_prompt_1,
                "Refactor the login handler in auth.rs",
                true
            ),
            PrePasteInputState::TargetPromptAlreadyDrafted
        );

        // Scenario 3: Restored multi-line Prompt 1 sitting inside `❯ ` while sending Prompt 2.
        let restored_multiline = "\
● Interrupted · What should Claude do instead?
────────────────────────────────────────
❯ Refactor the login handler
  and also update the unit tests
────────────────────────────────────────
  ? for shortcuts";
        let multi_draft = extract_non_empty_input_box_draft_lines(restored_multiline);
        assert_eq!(
            multi_draft,
            vec!["Refactor the login handler", "and also update the unit tests"]
        );
        assert!(draft_needs_multiline_clear(&multi_draft));
        assert_eq!(
            classify_pre_paste_input_box(restored_multiline, "Run cargo check", true),
            PrePasteInputState::StaleOtherDraft
        );

        // Scenario 4: Opaque collapsed paste token `[Pasted text #1 +12 lines]` from an
        // interrupted Prompt 1 MUST be classified as `StaleOtherDraft` (never falsely matched as
        // `TargetPromptAlreadyDrafted` for Prompt 2!) and triggers multi-line clear.
        let restored_pasted_token = "\
● Interrupted · What should Claude do instead?
────────────────────────────────────────
❯ [Pasted text #1 +12 lines]
────────────────────────────────────────
  ? for shortcuts";
        let token_draft = extract_non_empty_input_box_draft_lines(restored_pasted_token);
        assert_eq!(token_draft, vec!["[Pasted text #1 +12 lines]"]);
        assert!(draft_needs_multiline_clear(&token_draft));
        assert_eq!(
            classify_pre_paste_input_box(restored_pasted_token, "Prompt 2", true),
            PrePasteInputState::StaleOtherDraft
        );

        // Scenario 5: Busy Claude Code pane that STILL has a restored draft inside its bordered
        // input box should still classify as `StaleOtherDraft` so `C-e`+`C-u` clears it safely.
        let busy_with_bordered_draft = "\
✳ Thinking… (esc to interrupt)
────────────────────────────────────────
❯ Stale draft from prompt 1
────────────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        assert_eq!(
            classify_pre_paste_input_box(busy_with_bordered_draft, "Prompt 2", true),
            PrePasteInputState::StaleOtherDraft
        );
    }

    #[tokio::test]
    async fn api_tmux_ensure_strips_peer_auth_token_and_peer_base_url() {
        use axum::extract::{Path as AxumPath, State};
        use axum::routing::post;
        use axum::{Json, Router};
        use serde_json::json;

        let peer_router = Router::new().route(
            "/api/v1/agents/{id}/tmux/ensure",
            post(|| async {
                Json(json!({
                    "ok": true,
                    "tmux_session": "ae-remote-1",
                    "peer_auth_token": "leaked-downstream-secret",
                    "peer_base_url": "https://secret-peer.internal:8420",
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, peer_router).await;
        });

        let tmp = std::env::temp_dir().join(format!(
            "mdt-tmux-ensure-strip-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = crate::state::AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let agent_id = format!("agt-tmux-strip-{}", crate::short_id::random_hex(8));
        let peer = crate::peer_federation::PeerDaemon {
            infra_id: "peer-strip-test".into(),
            infra_name: "Peer Strip Test".into(),
            base_url: format!("http://{peer_addr}"),
            hosts: vec![],
            auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            configured_auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        crate::peer_federation::record_remote_session_route(&agent_id, &peer);

        let body = crate::tmux::api_tmux_ensure(State(state.clone()), AxumPath(agent_id.clone()))
            .await
            .expect("peer tmux ensure must succeed")
            .0;
        assert_eq!(body["ok"], true);
        assert_eq!(body["peer_infra_id"], "peer-strip-test");
        assert!(
            body.get("peer_auth_token").is_none(),
            "api_tmux_ensure must NEVER expose peer_auth_token"
        );
        assert!(
            body.get("peer_base_url").is_none(),
            "api_tmux_ensure must NEVER expose peer_base_url"
        );

        crate::peer_federation::forget_remote_session_route(&agent_id);
        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn tmux_ws_closes_immediately_on_expired_identity_and_unauthenticated_reject() {
        use axum::routing::get;
        use axum::Router;
        use futures_util::StreamExt;
        use std::time::Duration;
        use tokio_tungstenite::tungstenite::Message as PeerMsg;

        let tmp = std::env::temp_dir().join(format!(
            "mdt-tmux-ws-auth-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
            ..crate::state::AppConfig::default()
        };
        let state = crate::state::AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let expired_id = crate::auth::VerifiedOidcIdentity {
            sub: "sub-expired".into(),
            email: None,
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() - 5),
            device_session_id: None,
        };
        let app = Router::new()
            .route("/api/v1/agents/{id}/tmux/ws", get(crate::tmux::api_tmux_ws))
            .layer(axum::Extension(expired_id))
            .layer(axum::Extension(crate::auth::VerifiedOperatorAuth {
                method: "oidc",
            }))
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}/api/v1/agents/agt-any/tmux/ws?cols=80&rows=24");
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("tmux WS must close promptly on expired identity");
        assert!(
            matches!(first, None | Some(Ok(PeerMsg::Close(_))) | Some(Err(_))),
            "expected immediate Close frame on expired identity, got: {first:?}"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fast_interrupt_never_clears_draft_on_standalone_or_after_live_terminal_input() {
        use super::{
            clear_recent_interrupt, record_live_ws_input, record_tmux_interrupt,
            should_clear_tui_draft_after_interrupt, was_recently_interrupted,
            ws_input_arrived_since,
        };
        assert!(!should_clear_tui_draft_after_interrupt(false, false));
        assert!(!should_clear_tui_draft_after_interrupt(false, true));
        assert!(!should_clear_tui_draft_after_interrupt(true, true));
        assert!(should_clear_tui_draft_after_interrupt(true, false));

        let agent_id = format!("agt-fast-int-{}", uuid::Uuid::now_v7().simple());
        assert!(!was_recently_interrupted(
            &agent_id,
            std::time::Duration::from_secs(5)
        ));
        record_tmux_interrupt(&agent_id);
        assert!(was_recently_interrupted(
            &agent_id,
            std::time::Duration::from_secs(5)
        ));
        clear_recent_interrupt(&agent_id);
        assert!(!was_recently_interrupted(
            &agent_id,
            std::time::Duration::from_secs(5)
        ));

        let sess = format!("ae-ws-input-{}", uuid::Uuid::now_v7().simple());
        let before = std::time::Instant::now();
        assert!(!ws_input_arrived_since(&sess, before));
        record_live_ws_input(&format!("={sess}:0.0"));
        assert!(ws_input_arrived_since(&sess, before));
    }

    #[test]
    fn cargo_test_binary_path_matches_deps_harness_and_rejects_real_daemons() {
        use std::path::Path;
        assert!(super::is_cargo_test_binary_path(Path::new(
            "/repo/target/debug/deps/compute_infra-0123456789abcdef"
        )));
        assert!(super::is_cargo_test_binary_path(Path::new(
            "/repo/target/debug/build/metrodeck-server/6a4fe248c105dbad/out/compute_infra-6a4fe248c105dbad"
        )));
        assert!(super::is_cargo_test_binary_path(Path::new(
            "/repo/target/release/deps/metrodeck_server-fedcba9876543210.exe"
        )));
        assert!(!super::is_cargo_test_binary_path(Path::new(
            "/usr/local/bin/metrodeck-daemon"
        )));
        assert!(!super::is_cargo_test_binary_path(Path::new(
            "/repo/target/debug/metrodeck-daemon"
        )));
        assert!(!super::is_cargo_test_binary_path(Path::new(
            "/repo/target/debug/deps/metrodeck-daemon"
        )));
        assert!(
            super::tmux_socket_name()
                .as_deref()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "unit tests must always use an isolated tmux socket"
        );
    }
}
