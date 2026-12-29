//! Keeps the Claude Code CLI that sessions launch up to date.
//!
//! Claude Code's own updater only runs inside an interactive session, and is off entirely when
//! `autoUpdates` is false in `~/.claude.json` or `DISABLE_AUTOUPDATER=1` is set. On a host that
//! only runs agents for MetroDeck (and has not opted out), that leaves the CLI pinned to whatever
//! version was installed first. Model aliases (`opus`, `sonnet`) are resolved by the CLI, so an
//! old CLI silently keeps sessions on an older model.
//!
//! The daemon therefore runs `claude update` itself: a few minutes after start, then every few
//! hours — while respecting `METRODECK_DISABLE_CLI_AUTO_UPDATE=1`, `DISABLE_AUTOUPDATER=1`, and
//! `"autoUpdates": false` in `~/.claude.json`.
//!
//! A running session keeps the binary it was started with, so after every check the daemon also
//! looks for Claude sessions hosted here whose CLI is older than the installed one and restarts
//! them onto it, resuming their conversation (see [`sweep_stale_sessions`]). Busy sessions are
//! never interrupted: they are re-checked every [`RESTART_RECHECK_INTERVAL`] and restarted once
//! idle. Set `METRODECK_DISABLE_CLI_AUTO_RESTART=1` to keep updating but skip the restarts.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, AgentTransport, EntityStatus};
use serde_json::json;
use tokio::process::Command;

use crate::state::AppState;

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(5 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DISABLE_ENV: &str = "METRODECK_DISABLE_CLI_AUTO_UPDATE";
const CLAUDE_DISABLE_AUTOUPDATER_ENV: &str = "DISABLE_AUTOUPDATER";
const DISABLE_RESTART_ENV: &str = "METRODECK_DISABLE_CLI_AUTO_RESTART";
/// How often sessions that were busy when found stale are looked at again.
const RESTART_RECHECK_INTERVAL: Duration = Duration::from_secs(45);
/// Slack for the start-time fallback, so a process started around the moment the update
/// finished is not restarted on a guess.
const START_TIME_MARGIN: Duration = Duration::from_secs(5);
const PS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateOutcome {
    Updated { from: Option<String>, to: String },
    UpToDate { version: Option<String> },
    Unknown,
}

pub fn spawn_agent_cli_auto_updater(state: AppState) {
    if state.config.client_only
        || env_flag_set(DISABLE_ENV)
        || env_flag_set(CLAUDE_DISABLE_AUTOUPDATER_ENV)
    {
        tracing::info!("Claude Code auto-update disabled");
        return;
    }
    let restart = !env_flag_set(DISABLE_RESTART_ENV);
    if !restart {
        tracing::info!("restarting sessions onto updated Claude Code disabled");
    }
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        // When this daemon last installed an update; drives the start-time fallback.
        let mut updated_at: Option<Instant> = None;
        loop {
            let next_check = tokio::time::Instant::now() + CHECK_INTERVAL;
            let outcome = update_claude_cli_once().await;
            if matches!(outcome, Some(UpdateOutcome::Updated { .. })) {
                updated_at = Some(Instant::now());
            }
            if restart {
                let mut pending =
                    sweep_stale_sessions(&state, outcome.as_ref(), updated_at, None).await;
                while !pending.is_empty()
                    && tokio::time::Instant::now() + RESTART_RECHECK_INTERVAL < next_check
                {
                    tokio::time::sleep(RESTART_RECHECK_INTERVAL).await;
                    pending =
                        sweep_stale_sessions(&state, outcome.as_ref(), updated_at, Some(&pending))
                            .await;
                }
            }
            tokio::time::sleep_until(next_check).await;
        }
    });
}

fn env_flag_set(name: &str) -> bool {
    std::env::var(name).map(|v| env_value_is_true(&v)).unwrap_or(false)
}

fn env_value_is_true(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn claude_json_auto_updates_disabled_at(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("autoUpdates").and_then(|v| v.as_bool()) == Some(false)
}

fn claude_json_disables_auto_updates() -> bool {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    home.is_some_and(|h| claude_json_auto_updates_disabled_at(&h.join(".claude.json")))
}

fn is_sensitive_updater_env_var(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    const BLOCKED_PREFIXES: &[&str] = &["METRODECK_", "AE_", "VAULT_", "AWS_"];
    const BLOCKED_EXACT: &[&str] = &[
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GITLAB_TOKEN",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
    ];
    BLOCKED_PREFIXES.iter().any(|p| upper.starts_with(p))
        || BLOCKED_EXACT.iter().any(|k| upper == *k)
}

fn scrubbed_updater_env(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vars.into_iter()
        .filter(|(k, _)| {
            k.to_str()
                .map(|s| !is_sensitive_updater_env_var(s))
                .unwrap_or(false)
        })
        .collect()
}

async fn update_claude_cli_once() -> Option<UpdateOutcome> {
    if env_flag_set(DISABLE_ENV)
        || env_flag_set(CLAUDE_DISABLE_AUTOUPDATER_ENV)
        || claude_json_disables_auto_updates()
    {
        tracing::debug!("Claude Code auto-update opted out via env or ~/.claude.json");
        return None;
    }
    let Some(bin) = crate::integrations::resolve_binary_in_path("claude", None) else {
        tracing::debug!("Claude Code not installed; skipping CLI auto-update");
        return None;
    };
    let mut cmd = Command::new(&bin);
    cmd.arg("update")
        .env_clear()
        .envs(scrubbed_updater_env(std::env::vars_os()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(path) = path_with_dir_last(&bin) {
        // Without its own folder on PATH the CLI prints a "not in your PATH" warning and some
        // installs look up helpers by name; append rather than prepend so user-writable dirs
        // cannot shadow system binaries.
        cmd.env("PATH", path);
    }
    let out = match tokio::time::timeout(UPDATE_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            tracing::warn!(bin = %bin.display(), error = %e, "could not run `claude update`");
            return None;
        }
        Err(_) => {
            tracing::warn!(bin = %bin.display(), "`claude update` timed out");
            return None;
        }
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        let tail = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        tracing::warn!(bin = %bin.display(), status = ?out.status.code(), detail = tail, "`claude update` failed");
        return None;
    }
    let outcome = parse_update_outcome(&text);
    match &outcome {
        UpdateOutcome::Updated { from, to } => tracing::info!(
            from = from.as_deref().unwrap_or("unknown"),
            to = %to,
            "updated Claude Code"
        ),
        UpdateOutcome::UpToDate { version } => tracing::debug!(
            version = version.as_deref().unwrap_or("unknown"),
            "Claude Code is up to date"
        ),
        UpdateOutcome::Unknown => tracing::debug!("`claude update` finished"),
    }
    Some(outcome)
}

fn path_with_dir_last(bin: &Path) -> Option<std::ffi::OsString> {
    let dir = bin.parent()?;
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|cur| std::env::split_paths(&cur).collect())
        .unwrap_or_default();
    if !dirs.iter().any(|d| d == dir) {
        dirs.push(dir.to_path_buf());
    }
    std::env::join_paths(dirs).ok()
}

/// Reads `claude update` output, e.g. `Successfully updated from 2.1.257 to version 2.1.358` or
/// `Claude Code is up to date (2.1.358)`.
pub(crate) fn parse_update_outcome(text: &str) -> UpdateOutcome {
    let version_after = |s: &str, marker: &str| -> Option<String> {
        let rest = &s[s.find(marker)? + marker.len()..];
        let v: String = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        (!v.is_empty()).then_some(v)
    };
    for line in text.lines() {
        let l = line.trim();
        let lower = l.to_ascii_lowercase();
        if lower.contains("successfully updated") {
            if let Some(to) = version_after(l, "to version") {
                return UpdateOutcome::Updated { from: version_after(l, "from"), to };
            }
        }
    }
    for line in text.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if lower.contains("up to date") || lower.contains("already on the latest") {
            let version = line
                .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .find(|t| t.matches('.').count() >= 2)
                .map(String::from);
            return UpdateOutcome::UpToDate { version };
        }
    }
    UpdateOutcome::Unknown
}

// -----------------------------------------------------------------------------
// Restarting sessions onto the updated CLI
// -----------------------------------------------------------------------------

/// Agents already restarted for a given installed version, so a session that keeps launching
/// some other (older) binary is restarted once per version rather than on every re-check.
fn restarted_for() -> &'static Mutex<HashMap<String, String>> {
    static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Restarts this daemon's Claude sessions that run a CLI older than the installed one.
///
/// Considers Claude-runtime sessions in the local store that run natively here (Windows/WSL
/// cross targets are skipped: their processes are not visible to `ps`/`/proc` on this side).
/// Remote and federated sessions are not in the local store, or have no local tmux pane or ACP
/// child, so they drop out when no local process is found. `only` limits the pass to the ids a
/// previous pass deferred.
///
/// Stale detection, per session, from the Claude process under its tmux pane or ACP child:
/// 1. The running version, read from the executable path. The native installer runs
///    `.../claude/versions/<version>`; on Linux `/proc/<pid>/exe` names it reliably even after
///    the updater has replaced the launcher symlink. Stale when older than the installed version.
/// 2. Otherwise (macOS, where the exe path is not readable without extra tooling, or an npm
///    install where the process is `node`), and only if this daemon installed an update itself:
///    stale when the process started before that update finished, compared via `ps` elapsed time.
/// 3. Otherwise the session is left alone. Guessing wrong would restart sessions for nothing,
///    and a session that is restarted later for any reason picks up the new version anyway.
///
/// Stale sessions are restarted only when [`restart_gate`] says they are idle. Returns the ids
/// that were stale but busy, to be looked at again.
async fn sweep_stale_sessions(
    state: &AppState,
    outcome: Option<&UpdateOutcome>,
    updated_at: Option<Instant>,
    only: Option<&HashSet<String>>,
) -> HashSet<String> {
    let mut pending = HashSet::new();
    let Some(bin) = crate::integrations::resolve_binary_in_path("claude", None) else {
        return pending;
    };
    let Some(installed) = installed_version(&bin, outcome) else {
        tracing::debug!("installed Claude Code version unknown; not restarting sessions");
        return pending;
    };
    let sessions: Vec<AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.runtime == AgentRuntime::Claude)
        .filter(|s| {
            !crate::interop::is_cross_to_windows(s.execution_target)
                && !crate::interop::is_cross_to_wsl(s.execution_target)
        })
        .filter(|s| only.is_none_or(|ids| ids.contains(&s.entity_id)))
        .filter(|s| {
            restarted_for()
                .lock()
                .map(|m| m.get(&s.entity_id) != Some(&installed))
                .unwrap_or(true)
        })
        .collect();
    if sessions.is_empty() {
        return pending;
    }
    let Some(procs) = snapshot_processes().await else {
        tracing::debug!("could not list processes; not restarting sessions on updated Claude Code");
        return pending;
    };
    let since_update = updated_at.map(|t| t.elapsed());

    for spec in sessions {
        let id = spec.entity_id.as_str();
        let is_acp = spec.transport == AgentTransport::Acp;
        let root = if is_acp {
            state.acp.child_pid(id).await
        } else {
            tmux_pane_pid(&spec).await
        };
        let Some(cli) = root.and_then(|pid| find_claude_process(&procs, pid)) else {
            continue;
        };
        let running = running_version(cli);
        if !is_stale(running.as_deref(), &installed, cli.age, since_update) {
            continue;
        }
        let signals = if is_acp {
            acp_idle_signals(state, &spec).await
        } else {
            tmux_idle_signals(&spec).await
        };
        match restart_gate(&signals) {
            RestartGate::Skip => continue,
            RestartGate::Defer => {
                pending.insert(spec.entity_id.clone());
                continue;
            }
            RestartGate::RestartNow => {}
        }
        let restarted = if is_acp {
            restart_acp_session(state, &spec).await
        } else {
            crate::tmux::relaunch_tmux_session_for_updated_spec(state, id).await
        };
        if !restarted {
            // Raced with a new turn (ACP) or the pane went away; look again next pass.
            pending.insert(spec.entity_id.clone());
            continue;
        }
        if let Ok(mut m) = restarted_for().lock() {
            m.insert(spec.entity_id.clone(), installed.clone());
        }
        let from = running.as_deref().unwrap_or("an older version");
        let message = format!("Restarted on Claude Code {from} -> {installed}");
        tracing::info!(agent_id = %id, from = %from, to = %installed, "{message}");
        let _ = state.store.append_event(
            "agent.cli_restarted",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": id,
                "from": running,
                "to": installed,
                "transport": if is_acp { "acp" } else { "tmux" },
                "message": message,
            }),
        );
    }
    pending
}

/// The installed version: from the resolved binary's real path when it is a native install
/// (`~/.local/bin/claude` -> `.../versions/<version>`), else from what `claude update` printed.
fn installed_version(bin: &Path, outcome: Option<&UpdateOutcome>) -> Option<String> {
    std::fs::canonicalize(bin)
        .ok()
        .and_then(|p| version_from_exe_path(&p.to_string_lossy()))
        .or_else(|| match outcome? {
            UpdateOutcome::Updated { to, .. } => Some(to.clone()),
            UpdateOutcome::UpToDate { version } => version.clone(),
            UpdateOutcome::Unknown => None,
        })
}

/// Persist the live conversation id if the spec lacks one, then recycle the ACP child while
/// idle. The next prompt respawns it on the installed binary with `--resume`.
async fn restart_acp_session(state: &AppState, spec: &AgentSessionSpec) -> bool {
    let id = spec.entity_id.as_str();
    if spec.conversation_id.as_deref().map(str::trim).unwrap_or("").is_empty() {
        if let Some(cid) = state.acp.session_id(id).await {
            if let Ok(mut fresh) = state.store.get_agent_session(id) {
                fresh.conversation_id = Some(cid);
                let _ = state.store.upsert_agent_session(fresh);
            }
        }
    }
    state.acp.recycle_if_idle_preserving_transcript(id).await
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct IdleSignals {
    status: Option<EntityStatus>,
    /// A turn is in flight (ACP turn waiter, or busy chrome in the tmux pane).
    turn_active: bool,
    /// A permission request or choice dialog is waiting for the operator.
    awaiting_operator: bool,
    /// Prompts queued for delivery, or text typed into the TUI input box.
    pending_input: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartGate {
    RestartNow,
    /// Stale but busy; look again later.
    Defer,
    /// Not a session to restart (stopped, errored, or degraded: recovery owns those).
    Skip,
}

fn restart_gate(s: &IdleSignals) -> RestartGate {
    match s.status {
        Some(EntityStatus::Stopped | EntityStatus::Error | EntityStatus::Degraded) => {
            return RestartGate::Skip
        }
        Some(st) if st.is_busy() || st == EntityStatus::NeedsInput => return RestartGate::Defer,
        _ => {}
    }
    if s.turn_active || s.awaiting_operator || s.pending_input {
        RestartGate::Defer
    } else {
        RestartGate::RestartNow
    }
}

async fn acp_idle_signals(state: &AppState, spec: &AgentSessionSpec) -> IdleSignals {
    let id = spec.entity_id.as_str();
    IdleSignals {
        status: Some(spec.status),
        turn_active: state.acp.has_active_turn(id).await,
        awaiting_operator: state.acp.has_pending_permission(id).await,
        pending_input: !crate::engine::list_queued_prompts(id).is_empty(),
    }
}

async fn tmux_idle_signals(spec: &AgentSessionSpec) -> IdleSignals {
    let mut signals = IdleSignals {
        status: Some(spec.status),
        pending_input: !crate::engine::list_queued_prompts(&spec.entity_id).is_empty(),
        ..Default::default()
    };
    let sess = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    let distro = spec.execution_distro.as_deref();
    match crate::tmux::capture_pane_plain_for(&sess, spec.execution_target, distro).await {
        Ok(pane) => {
            signals.turn_active = crate::engine::pane_looks_busy(&pane);
            signals.awaiting_operator =
                crate::tmux::detect_interactive_prompt_in_pane(&pane).is_some();
            signals.pending_input |=
                !crate::tmux::extract_non_empty_input_box_draft_lines(&pane).is_empty();
        }
        // Cannot see the pane: do not act on it.
        Err(_) => signals.turn_active = true,
    }
    signals
}

async fn tmux_pane_pid(spec: &AgentSessionSpec) -> Option<u32> {
    let sess = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    let mut cmd =
        crate::tmux::tmux_command_for(spec.execution_target, spec.execution_distro.as_deref());
    cmd.args(["list-panes", "-t", &format!("={sess}"), "-F", "#{pane_pid}"]);
    let out = crate::tmux::run_tmux_output_with_timeout(&mut cmd, crate::tmux::TMUX_READ_TIMEOUT)
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().parse::<u32>().ok())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcInfo {
    pid: u32,
    ppid: u32,
    /// Time since the process started, from `ps` `etime`.
    age: Option<Duration>,
    args: String,
}

/// One `ps` call per pass: pid, parent, elapsed time and command line of every process. `ps`
/// with these POSIX fields exists on Linux and macOS; where it does not, nothing is restarted.
async fn snapshot_processes() -> Option<Vec<ProcInfo>> {
    let mut cmd = Command::new("ps");
    cmd.args(["-A", "-ww", "-o", "pid=,ppid=,etime=,args="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PS_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_ps_output(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_ps_output(text: &str) -> Vec<ProcInfo> {
    text.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let ppid = it.next()?.parse().ok()?;
            let age = parse_etime(it.next()?);
            let args = it.collect::<Vec<_>>().join(" ");
            Some(ProcInfo { pid, ppid, age, args })
        })
        .collect()
}

/// Parses `ps` elapsed time: `[[dd-]hh:]mm:ss`.
fn parse_etime(s: &str) -> Option<Duration> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let parts: Vec<u64> = rest.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (h, m, sec) = match parts.as_slice() {
        [m, s] => (0, *m, *s),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    Some(Duration::from_secs(((days * 24 + h) * 60 + m) * 60 + sec))
}

/// The Claude CLI process at or below `root` (breadth-first, so the CLI wins over anything it
/// spawned).
fn find_claude_process(procs: &[ProcInfo], root: u32) -> Option<&ProcInfo> {
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<&ProcInfo>> = HashMap::new();
    for p in procs {
        children.entry(p.ppid).or_default().push(p);
    }
    let mut queue: VecDeque<(&ProcInfo, usize)> = VecDeque::new();
    queue.push_back((by_pid.get(&root)?, 0));
    let mut seen = HashSet::new();
    while let Some((p, depth)) = queue.pop_front() {
        if !seen.insert(p.pid) {
            continue;
        }
        if is_claude_cli(&p.args) {
            return Some(p);
        }
        if depth < 6 {
            for c in children.get(&p.pid).into_iter().flatten() {
                queue.push_back((c, depth + 1));
            }
        }
    }
    None
}

fn is_claude_cli(args: &str) -> bool {
    let argv0 = args.split_whitespace().next().unwrap_or("");
    let base = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0).to_ascii_lowercase();
    base == "claude"
        || base == "claude.exe"
        || version_from_exe_path(argv0).is_some()
        || args.contains("@anthropic-ai/claude-code/cli")
}

fn running_version(p: &ProcInfo) -> Option<String> {
    proc_exe_version(p.pid)
        .or_else(|| version_from_exe_path(p.args.split_whitespace().next()?))
}

#[cfg(target_os = "linux")]
fn proc_exe_version(pid: u32) -> Option<String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    version_from_exe_path(&exe.to_string_lossy())
}

#[cfg(not(target_os = "linux"))]
fn proc_exe_version(_pid: u32) -> Option<String> {
    None
}

/// `.../claude/versions/2.1.358` (optionally `.exe`, or ` (deleted)` once the updater has
/// removed it) -> `2.1.358`.
fn version_from_exe_path(path: &str) -> Option<String> {
    let path = path.trim().trim_end_matches(" (deleted)");
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let i = parts.iter().position(|c| *c == "versions")?;
    let v = parts.get(i + 1)?.trim_end_matches(".exe");
    (v.starts_with(|c: char| c.is_ascii_digit()) && v.contains('.') && parts.len() == i + 2)
        .then(|| v.to_string())
}

/// Compares the numeric `major.minor.patch...` core; pre-release/build suffixes are ignored.
fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let parse = |v: &str| -> Option<Vec<u64>> {
        let core = v.trim().trim_start_matches('v');
        let core = core.split(['-', '+']).next()?;
        core.split('.').map(|n| n.parse().ok()).collect()
    };
    let (mut a, mut b) = (parse(a)?, parse(b)?);
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    Some(a.cmp(&b))
}

/// Whether a session's CLI should move to `installed`. See [`sweep_stale_sessions`].
fn is_stale(
    running: Option<&str>,
    installed: &str,
    process_age: Option<Duration>,
    since_update: Option<Duration>,
) -> bool {
    if let Some(running) = running {
        return compare_versions(running, installed) == Some(Ordering::Less);
    }
    match (process_age, since_update) {
        (Some(age), Some(since)) => age > since + START_TIME_MARGIN,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_update_output() {
        let updated = "Current version: 2.1.257\nChecking for updates to latest version...\n\n\
                       Updating to 2.1.358...\nSuccessfully updated from 2.1.257 to version 2.1.358\n";
        assert_eq!(
            parse_update_outcome(updated),
            UpdateOutcome::Updated { from: Some("2.1.257".into()), to: "2.1.358".into() }
        );
        assert_eq!(
            parse_update_outcome("Current version: 2.1.358\nClaude Code is up to date (2.1.358)\n"),
            UpdateOutcome::UpToDate { version: Some("2.1.358".into()) }
        );
        assert_eq!(parse_update_outcome("something else"), UpdateOutcome::Unknown);
    }

    #[test]
    fn reads_version_from_exe_path() {
        let v = |p: &str| version_from_exe_path(p);
        assert_eq!(v("/home/devuser/.local/share/claude/versions/2.1.257"), Some("2.1.257".into()));
        assert_eq!(
            v("/home/devuser/.local/share/claude/versions/2.1.257 (deleted)"),
            Some("2.1.257".into())
        );
        assert_eq!(
            v(r"C:\Users\devuser\.local\share\claude\versions\2.1.358.exe"),
            Some("2.1.358".into())
        );
        assert_eq!(v("/usr/bin/node"), None);
        assert_eq!(v("/home/devuser/.local/bin/claude"), None);
        assert_eq!(v("/home/devuser/.nvm/versions/node/v24.1.0/bin/node"), None);
    }

    #[test]
    fn compares_versions_numerically() {
        assert_eq!(compare_versions("2.1.99", "2.1.358"), Some(Ordering::Less));
        assert_eq!(compare_versions("2.1.358", "2.1.358"), Some(Ordering::Equal));
        assert_eq!(compare_versions("2.2", "2.1.358"), Some(Ordering::Greater));
        assert_eq!(compare_versions("2.1.358-beta.1", "2.1.358"), Some(Ordering::Equal));
        assert_eq!(compare_versions("garbage", "2.1.358"), None);
    }

    #[test]
    fn stale_detection_prefers_running_version_then_start_time() {
        let mins = |m: u64| Some(Duration::from_secs(m * 60));
        // Known running version decides, whatever the timing says.
        assert!(is_stale(Some("2.1.257"), "2.1.358", None, None));
        assert!(!is_stale(Some("2.1.358"), "2.1.358", mins(600), mins(1)));
        assert!(!is_stale(Some("2.1.400"), "2.1.358", mins(600), mins(1)));
        assert!(!is_stale(Some("not-a-version"), "2.1.358", mins(600), mins(1)));
        // Unknown version: stale only if it started before an update this daemon installed.
        assert!(is_stale(None, "2.1.358", mins(60), mins(10)));
        assert!(!is_stale(None, "2.1.358", mins(5), mins(10)));
        assert!(!is_stale(None, "2.1.358", Some(Duration::from_secs(602)), mins(10)));
        assert!(!is_stale(None, "2.1.358", mins(60), None));
        assert!(!is_stale(None, "2.1.358", None, mins(10)));
    }

    #[test]
    fn finds_claude_under_tmux_pane_and_reads_ps() {
        let ps = "    1     0 10-02:03:04 /sbin/init\n\
                  100     1    01:00:00 bash -l\n\
                  101   100    59:30 claude --resume 0000 --model opus\n\
                  102   101       10 /bin/sh -c npx some-mcp-server\n\
                  200     1       05 /home/devuser/.local/share/claude/versions/2.1.358 -p\n";
        let procs = parse_ps_output(ps);
        assert_eq!(procs.len(), 5);
        assert_eq!(procs[0].age, Some(Duration::from_secs(((10 * 24 + 2) * 60 + 3) * 60 + 4)));
        assert_eq!(procs[2].age, Some(Duration::from_secs(59 * 60 + 30)));
        assert_eq!(find_claude_process(&procs, 100).map(|p| p.pid), Some(101));
        assert_eq!(find_claude_process(&procs, 101).map(|p| p.pid), Some(101));
        assert_eq!(find_claude_process(&procs, 200).map(|p| p.pid), Some(200));
        assert_eq!(find_claude_process(&procs, 1).map(|p| p.pid), Some(200));
        assert_eq!(find_claude_process(&procs, 102), None);
        assert_eq!(find_claude_process(&procs, 999), None);
        assert!(is_claude_cli("node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"));
        assert!(!is_claude_cli("node /srv/acme/claude-helper.js"));
        assert_eq!(parse_etime("bogus"), None);
    }

    #[test]
    fn restarts_only_idle_sessions() {
        let idle = IdleSignals { status: Some(EntityStatus::Idle), ..Default::default() };
        assert_eq!(restart_gate(&idle), RestartGate::RestartNow);
        assert_eq!(
            restart_gate(&IdleSignals { status: Some(EntityStatus::Active), ..Default::default() }),
            RestartGate::RestartNow
        );
        for busy in [
            EntityStatus::Working,
            EntityStatus::WaitingOnSubagents,
            EntityStatus::Provisioning,
            EntityStatus::NeedsInput,
        ] {
            let s = IdleSignals { status: Some(busy), ..Default::default() };
            assert_eq!(restart_gate(&s), RestartGate::Defer, "{busy:?}");
        }
        for skip in [EntityStatus::Stopped, EntityStatus::Error, EntityStatus::Degraded] {
            let s = IdleSignals { status: Some(skip), ..Default::default() };
            assert_eq!(restart_gate(&s), RestartGate::Skip, "{skip:?}");
        }
        for s in [
            IdleSignals { turn_active: true, ..idle.clone() },
            IdleSignals { awaiting_operator: true, ..idle.clone() },
            IdleSignals { pending_input: true, ..idle.clone() },
        ] {
            assert_eq!(restart_gate(&s), RestartGate::Defer, "{s:?}");
        }
    }

    #[test]
    fn opt_out_values() {
        for v in ["1", "true", "YES", " on "] {
            assert!(env_value_is_true(v), "{v}");
        }
        for v in ["", "0", "false", "off", "no"] {
            assert!(!env_value_is_true(v), "{v}");
        }
        assert_ne!(DISABLE_ENV, DISABLE_RESTART_ENV);
    }

    #[test]
    fn installed_version_falls_back_to_update_output() {
        let bin = Path::new("/nonexistent/devuser/bin/claude");
        let updated = UpdateOutcome::Updated { from: None, to: "2.1.358".into() };
        assert_eq!(installed_version(bin, Some(&updated)), Some("2.1.358".into()));
        let same = UpdateOutcome::UpToDate { version: Some("2.1.300".into()) };
        assert_eq!(installed_version(bin, Some(&same)), Some("2.1.300".into()));
        assert_eq!(installed_version(bin, Some(&UpdateOutcome::Unknown)), None);
        assert_eq!(installed_version(bin, None), None);
    }

    #[test]
    fn honors_claude_json_auto_updates_false_and_scrubs_env_and_appends_path() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-cli-upd-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = tmp.join(".claude.json");
        std::fs::write(&cfg, r#"{"autoUpdates": false}"#).unwrap();
        assert!(claude_json_auto_updates_disabled_at(&cfg));
        std::fs::write(&cfg, r#"{"autoUpdates": true}"#).unwrap();
        assert!(!claude_json_auto_updates_disabled_at(&cfg));
        std::fs::write(&cfg, r#"{}"#).unwrap();
        assert!(!claude_json_auto_updates_disabled_at(&cfg));
        let _ = std::fs::remove_dir_all(&tmp);

        let sample: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            ("HOME".into(), "/home/dev".into()),
            ("LANG".into(), "en_US.UTF-8".into()),
            ("METRODECK_AUTH_TOKEN".into(), "secret".into()),
            ("AE_SECRET".into(), "secret".into()),
            ("VAULT_TOKEN".into(), "secret".into()),
            ("AWS_SECRET_ACCESS_KEY".into(), "secret".into()),
            ("GITHUB_TOKEN".into(), "ghp_123".into()),
            ("GH_TOKEN".into(), "ghp_456".into()),
            ("GITLAB_TOKEN".into(), "glpat_123".into()),
            ("OPENAI_API_KEY".into(), "sk-1".into()),
            ("ANTHROPIC_API_KEY".into(), "sk-ant".into()),
            ("GEMINI_API_KEY".into(), "gm-1".into()),
            ("GOOGLE_API_KEY".into(), "gg-1".into()),
        ];
        let scrubbed = scrubbed_updater_env(sample);
        let keys: Vec<String> = scrubbed
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(keys, vec!["HOME".to_string(), "LANG".to_string()]);

        let custom_dir = PathBuf::from("/custom/user/local/bin");
        let joined = path_with_dir_last(&custom_dir.join("claude")).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts.last(), Some(&custom_dir));
        if parts.len() > 1 {
            assert_ne!(parts.first(), Some(&custom_dir));
        }
    }
}
