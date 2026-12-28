//! OS-level control-plane headroom reservation & agent resource bounds (Linux).
//!
//! Ensures `metrodeck-daemon` always retains CPU, I/O, and memory headroom even when
//! multiple AI agent sessions run heavy Rust/Node builds or test suites concurrently:
//!
//! 1. **Daemon priority**: Systemd unit templates (`ae-daemon.service`, `metrodeck-daemon.service`)
//!    and live startup property updates request `CPUWeight=500`, `IOWeight=500`, and
//!    `MemoryLow=256M` (all unprivileged-safe under systemd `--user` cgroups v2).
//! 2. **Agent cgroup slice & scheduling priority**: Spawned agent processes (ACP and tmux) run
//!    at `nice +10` and best-effort lowest I/O priority (`ionice -c 2 -n 7`), and — when
//!    `systemd-run --user --scope` is available — inside `metrodeck-agents.slice` capped to
//!    `compute_policy.max_cpu_pct` (default `75%`, leaving at least `25%` of host CPU/I/O free
//!    for `metrodeck-daemon`, Tailscale, and SSH).

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::state::AppState;

pub const AGENTS_SLICE_NAME: &str = "metrodeck-agents.slice";
pub const DEFAULT_AGENT_MAX_CPU_PCT: u8 = 75;
pub const DEFAULT_AGENT_NICE: i32 = 10;
pub const DEFAULT_AGENT_MEMORY_HIGH_PCT: u8 = 85;

static SYSTEMD_USER_SCOPE_AVAILABLE: OnceLock<bool> = OnceLock::new();
static NICE_AVAILABLE: OnceLock<bool> = OnceLock::new();
static IONICE_AVAILABLE: OnceLock<bool> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentResourcePolicy {
    pub max_cpu_pct: u8,
    pub nice_level: i32,
    pub cpu_quota_total_pct: u32,
    pub memory_high_pct: u8,
    pub slice_name: &'static str,
}

/// Compute systemd `CPUQuota=` total percentage across all host CPUs.
///
/// For example, `max_cpu_pct = 75` on a 16-core machine yields `1200%` (12 cores max for agents,
/// guaranteeing 4 full cores for `metrodeck-daemon`, Tailscale, and SSH). Always keeps at least
/// `50%` so single-core VPS hosts remain usable.
pub fn compute_agent_cpu_quota_pct(max_cpu_pct: u8, num_cpus: usize) -> u32 {
    let pct = u32::from(max_cpu_pct.clamp(15, 95));
    let cores = (num_cpus.max(1) as u32).min(512);
    pct.saturating_mul(cores).max(50)
}

pub fn resource_limits_disabled() -> bool {
    std::env::var("METRODECK_DISABLE_AGENT_RESOURCE_LIMITS")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

pub fn resolve_agent_resource_policy(state: &AppState) -> AgentResourcePolicy {
    let configured = std::env::var("METRODECK_AGENT_MAX_CPU_PCT")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .unwrap_or_else(|| {
            let local_cfg = crate::infra_registry::get_local_infra_config(state);
            local_cfg.compute_policy.max_cpu_pct
        });
    let max_cpu_pct = if configured == 0 {
        DEFAULT_AGENT_MAX_CPU_PCT
    } else {
        configured.clamp(15, 95)
    };
    let num_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    AgentResourcePolicy {
        max_cpu_pct,
        nice_level: DEFAULT_AGENT_NICE,
        cpu_quota_total_pct: compute_agent_cpu_quota_pct(max_cpu_pct, num_cpus),
        memory_high_pct: DEFAULT_AGENT_MEMORY_HIGH_PCT,
        slice_name: AGENTS_SLICE_NAME,
    }
}

pub fn render_agents_slice_unit(policy: &AgentResourcePolicy) -> String {
    format!(
        "[Unit]\n\
         Description=MetroDeck Spawned Agent & Build Workloads (capped to preserve daemon headroom)\n\n\
         [Slice]\n\
         CPUAccounting=yes\n\
         IOAccounting=yes\n\
         MemoryAccounting=yes\n\
         CPUWeight=50\n\
         IOWeight=50\n\
         CPUQuota={quota}%\n\
         MemoryHigh={mem}%\n",
        quota = policy.cpu_quota_total_pct,
        mem = policy.memory_high_pct,
    )
}

fn systemd_user_scope_available() -> bool {
    SYSTEMD_USER_SCOPE_AVAILABLE.get().copied().unwrap_or(false)
}

fn nice_available() -> bool {
    NICE_AVAILABLE.get().copied().unwrap_or(false)
}

fn ionice_available() -> bool {
    IONICE_AVAILABLE.get().copied().unwrap_or(false)
}

/// Build prefix argv (`systemd-run --user --scope ...` or `nice`/`ionice`) for spawned agent
/// commands inside tmux panes. Returns empty on non-Linux hosts or when disabled/unprobed.
pub fn build_agent_prefix_argv(
    policy: &AgentResourcePolicy,
    use_systemd_scope: bool,
    has_nice: bool,
    has_ionice: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if use_systemd_scope {
        out.extend([
            "systemd-run".to_string(),
            "--user".to_string(),
            "--scope".to_string(),
            "--quiet".to_string(),
            format!("--slice={}", policy.slice_name),
            "-p".to_string(),
            "CPUWeight=50".to_string(),
            "-p".to_string(),
            "IOWeight=50".to_string(),
            "-p".to_string(),
            format!("CPUQuota={}%", policy.cpu_quota_total_pct),
            "-p".to_string(),
            format!("MemoryHigh={}%", policy.memory_high_pct),
            "--".to_string(),
        ]);
    }
    if has_ionice {
        out.extend([
            "ionice".to_string(),
            "-c".to_string(),
            "2".to_string(),
            "-n".to_string(),
            "7".to_string(),
        ]);
    }
    if has_nice {
        out.extend([
            "nice".to_string(),
            "-n".to_string(),
            policy.nice_level.to_string(),
        ]);
    }
    out
}

/// Active prefix argv for tmux-launched native Linux agents.
#[cfg(target_os = "linux")]
pub fn tmux_agent_prefix_args(state: &AppState) -> Vec<String> {
    if resource_limits_disabled() {
        return Vec::new();
    }
    let policy = resolve_agent_resource_policy(state);
    build_agent_prefix_argv(
        &policy,
        systemd_user_scope_available(),
        nice_available(),
        ionice_available(),
    )
}

#[cfg(not(target_os = "linux"))]
pub fn tmux_agent_prefix_args(_state: &AppState) -> Vec<String> {
    Vec::new()
}

/// Construct a `tokio::process::Command` for a spawned ACP child process with Linux headroom
/// isolation (`systemd-run --user --scope` when verified available, plus `pre_exec` `nice +10`
/// and best-effort lowest `ioprio` inherited by all descendant compilers/test runners).
///
/// On Unix, ALWAYS places the ACP child into its own process group (`setpgid(0, 0)`) so shutdown
/// and orphan reaping can terminate the entire session tree cleanly, and on Linux sets
/// `PR_SET_PDEATHSIG(SIGTERM)` with a parent-PID race check so even a `SIGKILL`/OOM daemon crash
/// never leaves an orphaned ACP agent running alongside a newly resumed copy after restart.
pub fn build_acp_child_command(
    state: &AppState,
    bin: &str,
    args: &[String],
    apply_headroom: bool,
) -> tokio::process::Command {
    #[cfg(target_os = "linux")]
    {
        let use_headroom = apply_headroom && !resource_limits_disabled();
        let (mut cmd, nice_opt) = if use_headroom {
            let policy = resolve_agent_resource_policy(state);
            let c = if systemd_user_scope_available() {
                let mut c = tokio::process::Command::new("systemd-run");
                c.args([
                    "--user",
                    "--scope",
                    "--quiet",
                    &format!("--slice={}", policy.slice_name),
                    "-p",
                    "CPUWeight=50",
                    "-p",
                    "IOWeight=50",
                    "-p",
                    &format!("CPUQuota={}%", policy.cpu_quota_total_pct),
                    "-p",
                    &format!("MemoryHigh={}%", policy.memory_high_pct),
                    "--",
                    bin,
                ]);
                c.args(args);
                c
            } else {
                let mut c = tokio::process::Command::new(bin);
                c.args(args);
                c
            };
            (c, Some(policy.nice_level))
        } else {
            let mut c = tokio::process::Command::new(bin);
            c.args(args);
            (c, None)
        };
        apply_linux_acp_child_pre_exec(&mut cmd, nice_opt);
        return cmd;
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = (state, apply_headroom);
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args);
        // SAFETY: Only async-signal-safe `setpgid(0, 0)` runs between `fork()` and `exec()`.
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setpgid(0, 0);
                Ok(())
            });
        }
        return cmd;
    }
    #[cfg(not(unix))]
    {
        let _ = (state, apply_headroom);
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args);
        cmd
    }
}

#[cfg(target_os = "linux")]
fn apply_linux_acp_child_pre_exec(cmd: &mut tokio::process::Command, nice_level: Option<i32>) {
    let parent_pid = unsafe { libc::getpid() };
    // SAFETY: Only async-signal-safe raw syscalls (`setpgid`, `prctl`, `getppid`, `_exit`,
    // `setpriority`, `ioprio_set`) are invoked between `fork()` and `exec()`; no heap
    // allocations, locks, or Rust std I/O occur.
    unsafe {
        cmd.pre_exec(move || {
            let _ = libc::setpgid(0, 0);
            let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0);
            // Close the race window where the parent daemon died between fork() and prctl().
            if libc::getppid() != parent_pid {
                libc::_exit(1);
            }
            if let Some(nice) = nice_level {
                let _ = libc::setpriority(libc::PRIO_PROCESS, 0, nice as libc::c_int);
                // IOPRIO_WHO_PROCESS = 1, IOPRIO_CLASS_BE = 2, priority = 7 (lowest best-effort)
                const IOPRIO_WHO_PROCESS: libc::c_long = 1;
                const IOPRIO_BE_LOWEST: libc::c_long = (2 << 13) | 7;
                let _ = libc::syscall(
                    libc::SYS_ioprio_set,
                    IOPRIO_WHO_PROCESS,
                    0 as libc::c_long,
                    IOPRIO_BE_LOWEST,
                );
            }
            Ok(())
        });
    }
}

/// Probe host capabilities and configure Linux daemon + agent slice headroom in a background
/// blocking task after the HTTP listener is bound (never delays startup, never fails boot).
pub fn spawn_daemon_headroom_setup(state: AppState) {
    #[cfg(target_os = "linux")]
    {
        if resource_limits_disabled() {
            return;
        }
        tokio::task::spawn_blocking(move || {
            init_daemon_headroom_linux_sync(&state);
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = state;
    }
}

#[cfg(target_os = "linux")]
fn command_succeeds_quickly(program: &str, args: &[&str]) -> bool {
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn init_daemon_headroom_linux_sync(state: &AppState) {
    let policy = resolve_agent_resource_policy(state);

    let has_nice = command_succeeds_quickly("nice", &["-n", "10", "true"]);
    let _ = NICE_AVAILABLE.set(has_nice);

    let has_ionice = command_succeeds_quickly("ionice", &["-c", "2", "-n", "7", "true"]);
    let _ = IONICE_AVAILABLE.set(has_ionice);

    // Ensure `metrodeck-agents.slice` exists in `~/.config/systemd/user` when systemd user
    // management is present, and apply live headroom weights to the daemon service if running
    // under systemd.
    let mut slice_ready = false;
    if let Ok(home) = std::env::var("HOME") {
        let unit_dir = PathBuf::from(&home).join(".config/systemd/user");
        if unit_dir.is_dir() {
            let slice_path = unit_dir.join(policy.slice_name);
            let desired = render_agents_slice_unit(&policy);
            let existing = std::fs::read_to_string(&slice_path).ok();
            let changed = existing.as_deref() != Some(desired.as_str());
            if !changed || std::fs::write(&slice_path, &desired).is_ok() {
                if changed {
                    let _ = command_succeeds_quickly("systemctl", &["--user", "daemon-reload"]);
                }
                slice_ready = true;
            }
        }
    }

    // Activate `metrodeck-agents.slice` first so its cgroup directory exists, then migrate any
    // pre-existing leftover agent/tmux/build processes out of this daemon's `.service` cgroup
    // BEFORE raising `CPUWeight=500` on the daemon service (so legacy builds can never inherit
    // `CPUWeight=500` and starve `tailscaled` or `sshd`).
    let scope_ok = slice_ready
        && command_succeeds_quickly(
            "systemd-run",
            &[
                "--user",
                "--scope",
                "--quiet",
                &format!("--slice={}", policy.slice_name),
                "true",
            ],
        );
    let _ = SYSTEMD_USER_SCOPE_AVAILABLE.set(scope_ok);

    let migrated_legacy_pids = if scope_ok {
        migrate_legacy_daemon_cgroup_children(&policy)
    } else {
        0
    };

    // Apply live daemon headroom properties on existing systemd --user installs (non-fatal).
    if std::env::var_os("INVOCATION_ID").is_some() {
        for unit in ["ae-daemon.service", "metrodeck-daemon.service"] {
            if command_succeeds_quickly("systemctl", &["--user", "is-active", "--quiet", unit]) {
                let _ = command_succeeds_quickly(
                    "systemctl",
                    &[
                        "--user",
                        "set-property",
                        unit,
                        "CPUWeight=500",
                        "IOWeight=500",
                        "MemoryLow=256M",
                    ],
                );
                break;
            }
        }
    }

    tracing::info!(
        systemd_agent_scope = scope_ok,
        nice_fallback = has_nice,
        ionice_fallback = has_ionice,
        max_cpu_pct = policy.max_cpu_pct,
        cpu_quota_pct = policy.cpu_quota_total_pct,
        migrated_legacy_pids = migrated_legacy_pids,
        "Linux daemon headroom & agent resource isolation initialized"
    );
}

/// Extract the unified cgroup v2 relative path (without leading `/`) from `/proc/self/cgroup`.
pub(crate) fn parse_cgroup_v2_self_path(proc_self_cgroup: &str) -> Option<&str> {
    for line in proc_self_cgroup.lines() {
        if let Some(rest) = line.strip_prefix("0::") {
            let trimmed = rest.trim().trim_start_matches('/');
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

/// Expand a systemd slice name (e.g. `metrodeck-agents.slice`) into its cgroup hierarchy path
/// segments (`metrodeck.slice/metrodeck-agents.slice`), matching systemd's dash-delimited tree.
pub(crate) fn systemd_slice_relative_path(slice_name: &str) -> Option<PathBuf> {
    let stem = slice_name.trim().strip_suffix(".slice")?;
    if stem.is_empty() || stem.contains('/') || stem.contains("..") {
        return None;
    }
    let mut rel = PathBuf::new();
    let mut prefix = String::new();
    for part in stem.split('-') {
        if part.is_empty() {
            return None;
        }
        if !prefix.is_empty() {
            prefix.push('-');
        }
        prefix.push_str(part);
        rel.push(format!("{prefix}.slice"));
    }
    Some(rel)
}

/// Given the daemon's own cgroup v2 relative path (e.g.
/// `user.slice/user-1000.slice/user@1000.service/app.slice/ae-daemon.service`), resolve the leaf
/// cgroup directory (`.../metrodeck.slice/metrodeck-agents.slice/legacy-agents`) under the same
/// `user@<uid>.service` root where pre-existing leftover tmux/agent processes can be safely moved
/// without signals or downtime.
pub(crate) fn resolve_legacy_agents_cgroup_paths(
    cgroup_root: &std::path::Path,
    self_rel_path: &str,
    slice_name: &str,
) -> Option<(PathBuf, PathBuf)> {
    let components: Vec<&str> = self_rel_path
        .split('/')
        .filter(|c| !c.is_empty())
        .collect();
    let last = *components.last()?;
    if !last.ends_with(".service") {
        return None;
    }
    let user_mgr_idx = components
        .iter()
        .position(|c| c.starts_with("user@") && c.ends_with(".service"))?;
    if user_mgr_idx >= components.len() - 1 {
        return None;
    }
    let slice_rel = systemd_slice_relative_path(slice_name)?;

    let mut self_dir = cgroup_root.to_path_buf();
    for c in &components {
        self_dir.push(c);
    }

    let mut target_slice_dir = cgroup_root.to_path_buf();
    for c in &components[..=user_mgr_idx] {
        target_slice_dir.push(c);
    }
    target_slice_dir.push(slice_rel);
    let legacy_leaf = target_slice_dir.join("legacy-agents");

    Some((self_dir, legacy_leaf))
}

#[cfg(target_os = "linux")]
fn migrate_legacy_daemon_cgroup_children(policy: &AgentResourcePolicy) -> usize {
    let Ok(proc_cg) = std::fs::read_to_string("/proc/self/cgroup") else {
        return 0;
    };
    let Some(self_rel) = parse_cgroup_v2_self_path(&proc_cg) else {
        return 0;
    };
    let Some((self_dir, legacy_leaf)) = resolve_legacy_agents_cgroup_paths(
        std::path::Path::new("/sys/fs/cgroup"),
        self_rel,
        policy.slice_name,
    ) else {
        return 0;
    };
    let Some(parent_slice) = legacy_leaf.parent() else {
        return 0;
    };
    if !parent_slice.is_dir() {
        return 0;
    }
    let Ok(procs_raw) = std::fs::read_to_string(self_dir.join("cgroup.procs")) else {
        return 0;
    };
    let my_pid = std::process::id();
    let other_pids: Vec<u32> = procs_raw
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .filter(|&pid| pid != my_pid)
        .collect();
    if other_pids.is_empty() {
        return 0;
    }
    if std::fs::create_dir_all(&legacy_leaf).is_err() {
        return 0;
    }
    let dst_procs = legacy_leaf.join("cgroup.procs");
    let mut moved = 0usize;
    for pid in other_pids {
        if std::fs::write(&dst_procs, format!("{pid}\n")).is_ok() {
            moved += 1;
            unsafe {
                let _ = libc::setpriority(
                    libc::PRIO_PROCESS,
                    pid as libc::id_t,
                    policy.nice_level as libc::c_int,
                );
                const IOPRIO_WHO_PROCESS: libc::c_long = 1;
                const IOPRIO_BE_LOWEST: libc::c_long = (2 << 13) | 7;
                let _ = libc::syscall(
                    libc::SYS_ioprio_set,
                    IOPRIO_WHO_PROCESS,
                    pid as libc::c_long,
                    IOPRIO_BE_LOWEST,
                );
            }
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_systemd_user_legacy_agents_cgroup_paths() {
        let proc_cg = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ae-daemon.service\n";
        let rel = parse_cgroup_v2_self_path(proc_cg).expect("cgroup v2 path");
        assert_eq!(
            rel,
            "user.slice/user-1000.slice/user@1000.service/app.slice/ae-daemon.service"
        );
        let (self_dir, legacy_leaf) = resolve_legacy_agents_cgroup_paths(
            std::path::Path::new("/sys/fs/cgroup"),
            rel,
            AGENTS_SLICE_NAME,
        )
        .expect("resolved legacy paths");
        assert_eq!(
            self_dir,
            PathBuf::from(
                "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/ae-daemon.service"
            )
        );
        assert_eq!(
            legacy_leaf,
            PathBuf::from(
                "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/metrodeck.slice/metrodeck-agents.slice/legacy-agents"
            )
        );
        // System-level or non-service paths are declined safely.
        assert!(resolve_legacy_agents_cgroup_paths(
            std::path::Path::new("/sys/fs/cgroup"),
            "system.slice/ae-daemon.service",
            AGENTS_SLICE_NAME
        )
        .is_none());
    }

    #[test]
    fn compute_agent_cpu_quota_pct_scales_with_cores_and_clamps_bounds() {
        assert_eq!(compute_agent_cpu_quota_pct(75, 16), 1200);
        assert_eq!(compute_agent_cpu_quota_pct(75, 4), 300);
        assert_eq!(compute_agent_cpu_quota_pct(75, 1), 75);
        // Very low pct still respects 50% floor on 1 core and 15% clamp
        assert_eq!(compute_agent_cpu_quota_pct(5, 1), 50);
        assert_eq!(compute_agent_cpu_quota_pct(5, 8), 120);
        // Never allows 100% — always reserves at least 5% headroom
        assert_eq!(compute_agent_cpu_quota_pct(100, 8), 760);
    }

    #[test]
    fn render_agents_slice_unit_includes_quota_weights_and_memory_high() {
        let policy = AgentResourcePolicy {
            max_cpu_pct: 75,
            nice_level: 10,
            cpu_quota_total_pct: 600,
            memory_high_pct: 85,
            slice_name: AGENTS_SLICE_NAME,
        };
        let rendered = render_agents_slice_unit(&policy);
        assert!(rendered.contains("[Slice]"));
        assert!(rendered.contains("CPUWeight=50"));
        assert!(rendered.contains("IOWeight=50"));
        assert!(rendered.contains("CPUQuota=600%"));
        assert!(rendered.contains("MemoryHigh=85%"));
    }

    #[test]
    fn build_agent_prefix_argv_builds_systemd_scope_and_nice_fallback_cleanly() {
        let policy = AgentResourcePolicy {
            max_cpu_pct: 75,
            nice_level: 10,
            cpu_quota_total_pct: 600,
            memory_high_pct: 85,
            slice_name: AGENTS_SLICE_NAME,
        };
        let with_scope = build_agent_prefix_argv(&policy, true, true, true);
        assert_eq!(with_scope[0], "systemd-run");
        assert!(with_scope.contains(&"--slice=metrodeck-agents.slice".to_string()));
        assert!(with_scope.contains(&"CPUQuota=600%".to_string()));
        assert!(with_scope.contains(&"ionice".to_string()));
        assert!(with_scope.contains(&"nice".to_string()));

        let fallback_only = build_agent_prefix_argv(&policy, false, true, true);
        assert_eq!(
            fallback_only,
            vec!["ionice", "-c", "2", "-n", "7", "nice", "-n", "10"]
        );

        let none = build_agent_prefix_argv(&policy, false, false, false);
        assert!(none.is_empty());
    }
}
