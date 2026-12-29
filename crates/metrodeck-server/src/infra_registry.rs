//! Managed Infra Registry, Embedded Local Infra Mode (`/infra/v1/*`), and 1-Click Installers.
//!
//! Each registered VM/Server/Control-Plane is one `ManagedInfraSpec`. All secret auth tokens
//! live strictly inside `<data_dir>/vault/infra-auth/` (NEVER in SQLite or `portable/`).

use std::path::{Path, PathBuf};
use std::process::Stdio;

use metrodeck_protocol::{
    ComputeTelemetry, ConnectInfraRequest, DiskTelemetry, HealthState, InfraAuthMode,
    InfraConnectivityMode, InfraEndpointCandidate, InfraEndpointKind, InfraKind,
    InfraOidcSettings, InfraSetupState, InfraTelemetryIngest, InstallInfraProviderRequest,
    InstallInfraSshRequest, LocalHostInfraConfig, ManagedInfraMode, ManagedInfraSpec,
    SessionAllocationMode, SetupNetbirdRequest, SetupNetbirdResponse, SetupTailscaleRequest,
    SetupTailscaleResponse, SyncIdentityProvider,
};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::state::AppState;

pub(crate) const LOCAL_INFRA_SETTING_KEY: &str = "local_host_infra_config";

// -----------------------------------------------------------------------------
// Local Secrets Vault (strictly separated from `portable/`)
// -----------------------------------------------------------------------------

pub fn vault_root_dir(state: &AppState) -> PathBuf {
    let base = state
        .config
        .workspaces_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("data"));
    let dir = base.join("vault");
    if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(dir)
    }
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn write_vault_secret(path: &Path, secret: &str) -> Result<(), String> {
    crate::net_security::write_secret_file_atomic(path, secret.as_bytes())
        .map_err(|e| format!("write vault secret: {e}"))
}

pub fn save_infra_token(state: &AppState, infra_id: &str, token: &str) -> Result<(), String> {
    let path = vault_root_dir(state)
        .join("infra-auth")
        .join(format!("{}.token", sanitize_id(infra_id)));
    write_vault_secret(&path, token.trim())
}

pub fn load_infra_token(state: &AppState, infra_id: &str) -> Option<String> {
    let path = vault_root_dir(state)
        .join("infra-auth")
        .join(format!("{}.token", sanitize_id(infra_id)));
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn delete_infra_token(state: &AppState, infra_id: &str) {
    let path = vault_root_dir(state)
        .join("infra-auth")
        .join(format!("{}.token", sanitize_id(infra_id)));
    let _ = std::fs::remove_file(path);
}

pub(crate) fn local_infra_token_path(state: &AppState) -> PathBuf {
    vault_root_dir(state).join("local-infra.token")
}

pub(crate) fn load_local_infra_pairing_token(state: &AppState) -> Option<String> {
    std::fs::read_to_string(local_infra_token_path(state))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Security (NET-R7-L1): Generate 256-bit CSPRNG pairing tokens via `ring::rand::SystemRandom`
/// instead of predictable timestamp-based UUIDv7 values.
fn generate_csprng_pairing_token() -> Result<String, String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    rng.fill(&mut bytes)
        .map_err(|_| "CSPRNG failure generating pairing token".to_string())?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(format!("aei_{hex}"))
}

fn load_or_generate_local_pairing_token(state: &AppState, rotate: bool) -> Result<(String, String), String> {
    let path = local_infra_token_path(state);
    if !rotate {
        if let Ok(existing) = std::fs::read_to_string(&path) {
            let t = existing.trim().to_string();
            if !t.is_empty() {
                return Ok((t.clone(), mask_token(&t)));
            }
        }
    }
    let raw = generate_csprng_pairing_token()?;
    write_vault_secret(&path, &raw)?;
    Ok((raw.clone(), mask_token(&raw)))
}

fn mask_token(token: &str) -> String {
    let len = token.len();
    if len <= 8 {
        return "aei_••••".into();
    }
    format!("{}••••{}", &token[..4], &token[len - 4..])
}

// -----------------------------------------------------------------------------
// Local Host Telemetry Probe (Linux /proc, Windows kernel32, macOS sysctl)
// -----------------------------------------------------------------------------

static RUNTIME_DB_PATH: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> =
    std::sync::OnceLock::new();
/// `(peak_ms, observed_at)` decaying peak for recent SQLite probe latency (2-minute window).
static DB_PROBE_LATENCY_STATE: std::sync::OnceLock<
    std::sync::Mutex<Option<(u64, std::time::Instant)>>,
> = std::sync::OnceLock::new();
/// `(peak_ms, observed_at)` decaying peak for Tokio event-loop wake lag (5-minute window).
static EVENT_LOOP_STALL_STATE: std::sync::OnceLock<
    std::sync::Mutex<Option<(u64, std::time::Instant)>>,
> = std::sync::OnceLock::new();

pub fn register_runtime_db_path(path: PathBuf) {
    let cell = RUNTIME_DB_PATH.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = cell.lock() {
        *guard = Some(path);
    }
}

fn current_runtime_db_path() -> Option<PathBuf> {
    RUNTIME_DB_PATH
        .get()
        .and_then(|c| c.lock().ok().and_then(|g| g.clone()))
}

pub fn record_db_probe_latency_ms(ms: u64) {
    let now = std::time::Instant::now();
    let cell = DB_PROBE_LATENCY_STATE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = cell.lock() {
        let should_replace = match *guard {
            None => true,
            Some((prev_ms, prev_at)) => {
                ms >= prev_ms || now.duration_since(prev_at) >= std::time::Duration::from_secs(120)
            }
        };
        if should_replace {
            *guard = Some((ms, now));
        }
    }
}

fn current_db_probe_latency_ms() -> Option<u64> {
    let now = std::time::Instant::now();
    let cell = DB_PROBE_LATENCY_STATE.get()?;
    let guard = cell.lock().ok()?;
    let (ms, at) = (*guard)?;
    if now.duration_since(at) <= std::time::Duration::from_secs(180) {
        Some(ms)
    } else {
        None
    }
}

fn record_event_loop_lag_ms(lag_ms: u64) {
    let now = std::time::Instant::now();
    let cell = EVENT_LOOP_STALL_STATE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = cell.lock() {
        let should_replace = match *guard {
            None => true,
            Some((prev_ms, prev_at)) => {
                lag_ms >= prev_ms
                    || now.duration_since(prev_at) >= std::time::Duration::from_secs(300)
            }
        };
        if should_replace {
            *guard = Some((lag_ms, now));
        }
    }
}

fn current_event_loop_stall_ms() -> Option<u64> {
    let now = std::time::Instant::now();
    let cell = EVENT_LOOP_STALL_STATE.get()?;
    let guard = cell.lock().ok()?;
    let (ms, at) = (*guard)?;
    if now.duration_since(at) <= std::time::Duration::from_secs(360) {
        Some(ms)
    } else {
        None
    }
}

/// Spawn a lightweight 2s Tokio wake-lag watchdog that captures event-loop / disk-induced
/// daemon stalls across all OSes (Linux, macOS, Windows) with a 5-minute decaying peak.
pub fn spawn_event_loop_stall_watchdog() {
    static WATCHDOG_STARTED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if WATCHDOG_STARTED
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        return;
    }
    tokio::spawn(async move {
        let step = std::time::Duration::from_secs(2);
        loop {
            let started = std::time::Instant::now();
            tokio::time::sleep(step).await;
            let elapsed = started.elapsed();
            let lag_ms = elapsed
                .saturating_sub(step)
                .as_millis()
                .min(u64::MAX as u128) as u64;
            record_event_loop_lag_ms(lag_ms);
            if lag_ms >= 5_000 {
                tracing::warn!(
                    lag_ms,
                    "daemon event loop stalled (likely host disk or CPU saturation)"
                );
            }
        }
    });
}

fn current_db_size_mb() -> Option<f64> {
    let db_path = current_runtime_db_path()?;
    let main_bytes = std::fs::metadata(&db_path).ok()?.len();
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let wal_bytes = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    let total_mb = (main_bytes.saturating_add(wal_bytes)) as f64 / (1024.0 * 1024.0);
    Some((total_mb * 10.0).round() / 10.0)
}

/// Parse Linux `/proc/pressure/io` `some avg10=XX.XX` percentage.
#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn parse_proc_pressure_io_avg10(raw: &str) -> Option<f64> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("some ") {
            continue;
        }
        for tok in trimmed.split_whitespace().skip(1) {
            if let Some(val) = tok.strip_prefix("avg10=") {
                if let Ok(pct) = val.parse::<f64>() {
                    if pct.is_finite() {
                        return Some((pct.clamp(0.0, 100.0) * 10.0).round() / 10.0);
                    }
                }
            }
        }
    }
    None
}

/// Parse Linux `/proc/diskstats` into `dev_name -> (sectors_read, sectors_written, ms_doing_io)`.
#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn parse_proc_diskstats(raw: &str) -> std::collections::HashMap<String, (u64, u64, u64)> {
    let mut out = std::collections::HashMap::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 13 {
            continue;
        }
        let dev = cols[2];
        if dev.starts_with("loop") || dev.starts_with("ram") {
            continue;
        }
        let Ok(read_sectors) = cols[5].parse::<u64>() else {
            continue;
        };
        let Ok(write_sectors) = cols[9].parse::<u64>() else {
            continue;
        };
        let Ok(io_ms) = cols[12].parse::<u64>() else {
            continue;
        };
        out.insert(dev.to_string(), (read_sectors, write_sectors, io_ms));
    }
    out
}

#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn unescape_proc_mount_field(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn parse_proc_mounts_local(raw: &str) -> Vec<(String, String, String)> {
    const LOCAL_FS: &[&str] = &[
        "ext4", "ext3", "ext2", "xfs", "btrfs", "zfs", "f2fs", "ntfs", "ntfs3", "vfat", "exfat",
        "fuseblk", "apfs",
    ];
    let mut out = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        let dev = unescape_proc_mount_field(cols[0]);
        let mount = unescape_proc_mount_field(cols[1]);
        let fs = cols[2];
        if !LOCAL_FS.contains(&fs) {
            continue;
        }
        if !dev.starts_with("/dev/") || dev.starts_with("/dev/loop") {
            continue;
        }
        if mount.starts_with("/boot")
            || mount.starts_with("/snap/")
            || mount.starts_with("/var/lib/docker/")
            || mount.starts_with("/var/lib/containerd/")
            || mount.starts_with("/run/")
            || mount.starts_with("/sys/")
            || mount.starts_with("/proc/")
            || mount.starts_with("/dev/")
        {
            continue;
        }
        out.push((dev, mount, fs.to_string()));
    }
    out
}

#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn parent_block_device(dev: &str) -> Option<String> {
    if let Some(pos) = dev.rfind('p') {
        if dev.starts_with("nvme") || dev.starts_with("mmcblk") {
            let suffix = &dev[pos + 1..];
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
                return Some(dev[..pos].to_string());
            }
        }
    }
    let trimmed = dev.trim_end_matches(|c: char| c.is_ascii_digit());
    if !trimmed.is_empty() && trimmed.len() < dev.len() && !trimmed.starts_with("dm-") {
        return Some(trimmed.to_string());
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_df_kl_disks(raw: &str, db_path: Option<&Path>) -> Vec<DiskTelemetry> {
    let mut disks: Vec<DiskTelemetry> = Vec::new();
    let mut seen_devs = std::collections::HashSet::new();
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 9 {
            continue;
        }
        let dev = cols[0];
        if !dev.starts_with("/dev/") {
            continue;
        }
        let mount = cols[8..].join(" ");
        if mount != "/" && !mount.starts_with("/Volumes/") {
            continue;
        }
        if !seen_devs.insert(dev.to_string()) {
            continue;
        }
        let Ok(total_kb) = cols[1].parse::<f64>() else {
            continue;
        };
        let Ok(used_kb) = cols[2].parse::<f64>() else {
            continue;
        };
        let to_gb = |kb: f64| ((kb / (1024.0 * 1024.0)) * 10.0).round() / 10.0;
        let total_gb = to_gb(total_kb);
        let used_gb = to_gb(used_kb);
        if total_gb < 1.0 && mount != "/" {
            continue;
        }
        let short_dev = dev.strip_prefix("/dev/").unwrap_or(dev).to_string();
        disks.push(DiskTelemetry {
            mount_point: mount,
            device: Some(short_dev),
            fs_type: Some("apfs".to_string()),
            used_gb,
            total_gb,
            ..Default::default()
        });
    }
    if let Some(db) = db_path {
        let db_str = db.to_string_lossy();
        let mut best_idx: Option<(usize, usize)> = None;
        for (i, d) in disks.iter().enumerate() {
            let matches = d.mount_point == "/"
                || db_str.as_ref() == d.mount_point
                || db_str.starts_with(&format!("{}/", d.mount_point));
            if matches {
                let len = d.mount_point.len();
                if best_idx.map(|(_, l)| len > l).unwrap_or(true) {
                    best_idx = Some((i, len));
                }
            }
        }
        if let Some((idx, _)) = best_idx {
            disks[idx].is_db_disk = true;
        }
    }
    disks
}

/// Parse `df -k /` (POSIX 1024-byte blocks) into `(used_gb, total_gb)` rounded to 0.1 GB.
#[cfg(any(all(unix, not(target_os = "linux")), test))]
fn parse_df_k_output(raw: &str) -> (Option<f64>, Option<f64>) {
    // Handle wrapped lines (long device name on line 1, metrics on line 2).
    let lines: Vec<&str> = raw.lines().skip(1).collect();
    let joined = lines.join(" ");
    let cols: Vec<&str> = joined.split_whitespace().collect();
    if cols.len() >= 4 {
        let total_kb = cols[1].parse::<f64>().ok();
        let used_kb = cols[2].parse::<f64>().ok();
        let to_gb = |kb: f64| ((kb / (1024.0 * 1024.0)) * 10.0).round() / 10.0;
        return (used_kb.map(to_gb), total_kb.map(to_gb));
    }
    (None, None)
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_vm_stat_used_mb(raw: &str) -> Option<u64> {
    let mut page_size: u64 = 4096;
    let mut active: u64 = 0;
    let mut wired: u64 = 0;
    let mut compressed: u64 = 0;
    let mut found_any = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find("page size of ") {
            let rest = &trimmed[idx + "page size of ".len()..];
            if let Some(ps) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                if ps > 0 {
                    page_size = ps;
                }
            }
            continue;
        }
        let parse_pages = |prefix: &str| -> Option<u64> {
            trimmed
                .strip_prefix(prefix)
                .and_then(|rest| rest.trim().trim_end_matches('.').parse::<u64>().ok())
        };
        if let Some(v) = parse_pages("Pages active:") {
            active = v;
            found_any = true;
        } else if let Some(v) = parse_pages("Pages wired down:") {
            wired = v;
            found_any = true;
        } else if let Some(v) = parse_pages("Pages occupied by compressor:") {
            compressed = v;
            found_any = true;
        }
    }
    if !found_any {
        return None;
    }
    let bytes = active
        .saturating_add(wired)
        .saturating_add(compressed)
        .saturating_mul(page_size);
    Some(bytes / (1024 * 1024))
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_loadavg_pct(raw: &str, cores: f64) -> Option<f64> {
    let cleaned = raw.trim().trim_start_matches('{').trim_end_matches('}').trim();
    let load1 = cleaned.split_whitespace().next()?.parse::<f64>().ok()?;
    let denom = if cores > 0.0 { cores } else { 4.0 };
    Some((((load1 / denom) * 100.0).clamp(0.0, 100.0) * 10.0).round() / 10.0)
}

#[cfg(any(target_os = "windows", test))]
fn compute_win_cpu_pct(prev: (u64, u64, u64), curr: (u64, u64, u64)) -> Option<f64> {
    let idle_delta = curr.0.saturating_sub(prev.0);
    let kernel_delta = curr.1.saturating_sub(prev.1);
    let user_delta = curr.2.saturating_sub(prev.2);
    // On Windows, `kernel_time` includes `idle_time`.
    let total = kernel_delta.saturating_add(user_delta);
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle_delta);
    let pct = ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
    Some((pct * 10.0).round() / 10.0)
}

#[cfg(target_os = "windows")]
pub fn collect_local_compute_telemetry() -> ComputeTelemetry {
    #[repr(C)]
    struct FileTime {
        low_date_time: u32,
        high_date_time: u32,
    }

    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        fn GetTickCount64() -> u64;
        fn GetSystemTimes(
            lp_idle_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
    }

    fn read_win_system_times() -> Option<(u64, u64, u64)> {
        let mut idle = FileTime { low_date_time: 0, high_date_time: 0 };
        let mut kernel = FileTime { low_date_time: 0, high_date_time: 0 };
        let mut user = FileTime { low_date_time: 0, high_date_time: 0 };
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return None;
        }
        let to_u64 = |ft: &FileTime| ((ft.high_date_time as u64) << 32) | (ft.low_date_time as u64);
        Some((to_u64(&idle), to_u64(&kernel), to_u64(&user)))
    }

    // Memory via GlobalMemoryStatusEx
    let mut memory_total_mb = None;
    let mut memory_used_mb = None;
    {
        let mut ms = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 && ms.ull_total_phys > 0 {
            memory_total_mb = Some(ms.ull_total_phys / (1024 * 1024));
            memory_used_mb = Some(ms.ull_total_phys.saturating_sub(ms.ull_avail_phys) / (1024 * 1024));
        }
    }

    // Uptime via GetTickCount64
    let uptime_sec = Some(unsafe { GetTickCount64() } / 1000);

    // CPU % via GetSystemTimes delta across polls (brief 80ms warm-up on very first sample)
    static WIN_CPU_STATE: std::sync::OnceLock<std::sync::Mutex<(Option<(u64, u64, u64)>, Option<f64>)>> =
        std::sync::OnceLock::new();
    let cpu_usage_pct = {
        let cell = WIN_CPU_STATE.get_or_init(|| std::sync::Mutex::new((None, None)));
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0.is_none() {
            let first = read_win_system_times();
            if let Some(t1) = first {
                drop(guard);
                std::thread::sleep(std::time::Duration::from_millis(80));
                let second = read_win_system_times();
                let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t2) = second {
                    let pct = compute_win_cpu_pct(t1, t2);
                    guard.0 = Some(t2);
                    if pct.is_some() {
                        guard.1 = pct;
                    }
                    guard.1
                } else {
                    guard.0 = Some(t1);
                    guard.1
                }
            } else {
                guard.1
            }
        } else if let Some(curr) = read_win_system_times() {
            let pct = guard.0.and_then(|prev| compute_win_cpu_pct(prev, curr));
            if let Some(p) = pct {
                guard.0 = Some(curr);
                guard.1 = Some(p);
            }
            guard.1
        } else {
            guard.1
        }
    };

    // All fixed local drives via GetLogicalDrives + GetDriveTypeW(DRIVE_FIXED=3) + GetDiskFreeSpaceExW
    let sys_drive = std::env::var("SystemDrive")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "C:".to_string());
    let sys_root = if sys_drive.ends_with('\\') {
        sys_drive.to_ascii_uppercase()
    } else {
        format!("{}\\", sys_drive.to_ascii_uppercase())
    };
    let db_drive_prefix = current_runtime_db_path()
        .and_then(|p| p.to_str().map(|s| s.to_ascii_uppercase()))
        .and_then(|s| s.get(0..2).map(|p| format!("{p}\\")));
    let mut disk_total_gb = None;
    let mut disk_used_gb = None;
    let mut disks: Vec<DiskTelemetry> = Vec::new();
    let drive_mask = unsafe { GetLogicalDrives() };
    let to_gb = |b: u64| (((b as f64) / (1024.0 * 1024.0 * 1024.0)) * 10.0).round() / 10.0;
    for bit in 0..26u32 {
        if (drive_mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        // DRIVE_FIXED == 3
        if unsafe { GetDriveTypeW(wide.as_ptr()) } != 3 {
            continue;
        }
        let mut avail: u64 = 0;
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) } != 0
            && total > 0
        {
            let total_gb = to_gb(total);
            let used_gb = to_gb(total.saturating_sub(free));
            let is_db_disk = db_drive_prefix.as_deref() == Some(root.as_str());
            if root == sys_root {
                disk_total_gb = Some(total_gb);
                disk_used_gb = Some(used_gb);
            }
            disks.push(DiskTelemetry {
                mount_point: root,
                device: Some(format!("{letter}:")),
                fs_type: None,
                used_gb,
                total_gb,
                is_db_disk,
                ..Default::default()
            });
        }
    }
    if disk_total_gb.is_none() {
        if let Some(first) = disks.first() {
            disk_total_gb = Some(first.total_gb);
            disk_used_gb = Some(first.used_gb);
        }
    }

    ComputeTelemetry {
        cpu_usage_pct,
        memory_used_mb,
        memory_total_mb,
        disk_used_gb,
        disk_total_gb,
        temperature_c: None,
        uptime_sec,
        active_vms: None,
        disks,
        io_pressure_avg10_pct: None,
        db_latency_ms: current_db_probe_latency_ms(),
        db_size_mb: current_db_size_mb(),
        event_loop_stall_ms: current_event_loop_stall_ms(),
    }
}

#[cfg(target_os = "macos")]
pub fn collect_local_compute_telemetry() -> ComputeTelemetry {
    let memory_total_mb = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
        .map(|b| b / (1024 * 1024));

    let memory_used_mb = std::process::Command::new("vm_stat")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_macos_vm_stat_used_mb(&String::from_utf8_lossy(&o.stdout)))
        .map(|used| match memory_total_mb {
            Some(total) => used.min(total),
            None => used,
        });

    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(4.0);
    let cpu_usage_pct = std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_macos_loadavg_pct(&String::from_utf8_lossy(&o.stdout), cores));

    let uptime_sec = std::process::Command::new("sysctl")
        .args(["-n", "kern.boottime"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let txt = String::from_utf8_lossy(&o.stdout);
            let sec_idx = txt.find("sec = ")?;
            let rest = &txt[sec_idx + "sec = ".len()..];
            let boot_sec = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse::<i64>().ok()?;
            let now = Utc::now().timestamp();
            Some(now.saturating_sub(boot_sec) as u64)
        });

    let db_path = current_runtime_db_path();
    let disks = std::process::Command::new("df")
        .args(["-kl"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_macos_df_kl_disks(&String::from_utf8_lossy(&o.stdout), db_path.as_deref()))
        .unwrap_or_default();

    let (disk_used_gb, disk_total_gb) = disks
        .iter()
        .find(|d| d.mount_point == "/")
        .or_else(|| disks.first())
        .map(|d| (Some(d.used_gb), Some(d.total_gb)))
        .unwrap_or_else(|| {
            std::process::Command::new("df")
                .args(["-k", "/"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| parse_df_k_output(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or((None, None))
        });

    ComputeTelemetry {
        cpu_usage_pct,
        memory_used_mb,
        memory_total_mb,
        disk_used_gb,
        disk_total_gb,
        temperature_c: None,
        uptime_sec,
        active_vms: None,
        disks,
        io_pressure_avg10_pct: None,
        db_latency_ms: current_db_probe_latency_ms(),
        db_size_mb: current_db_size_mb(),
        event_loop_stall_ms: current_event_loop_stall_ms(),
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn collect_local_compute_telemetry() -> ComputeTelemetry {
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_avail_kb: Option<u64> = None;
    if let Ok(raw) = std::fs::read_to_string("/proc/meminfo") {
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                mem_total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                mem_avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
            }
        }
    }
    let memory_total_mb = mem_total_kb.map(|kb| kb / 1024);
    let memory_used_mb = match (mem_total_kb, mem_avail_kb) {
        (Some(t), Some(a)) => Some(t.saturating_sub(a) / 1024),
        _ => None,
    };

    let uptime_sec = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .map(|f| f as u64);

    let cpu_usage_pct = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .map(|load1| {
            let cores = std::thread::available_parallelism()
                .map(|n| n.get() as f64)
                .unwrap_or(4.0);
            (((load1 / cores) * 100.0).clamp(0.0, 100.0) * 10.0).round() / 10.0
        });

    let io_pressure_avg10_pct = std::fs::read_to_string("/proc/pressure/io")
        .ok()
        .and_then(|raw| parse_proc_pressure_io_avg10(&raw));

    // Compute live per-device read/write MB/s and busy % from `/proc/diskstats` deltas.
    type DiskRateMap = std::collections::HashMap<String, (f64, f64, f64)>;
    type DiskSampleState = (
        Option<(std::time::Instant, std::collections::HashMap<String, (u64, u64, u64)>)>,
        DiskRateMap,
    );
    static LINUX_DISKSTATS_STATE: std::sync::OnceLock<std::sync::Mutex<DiskSampleState>> =
        std::sync::OnceLock::new();
    let disk_rates: DiskRateMap = if let Ok(raw) = std::fs::read_to_string("/proc/diskstats") {
        let now = std::time::Instant::now();
        let curr = parse_proc_diskstats(&raw);
        let cell = LINUX_DISKSTATS_STATE
            .get_or_init(|| std::sync::Mutex::new((None, std::collections::HashMap::new())));
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        let should_update = match &guard.0 {
            None => true,
            Some((prev_at, _)) => now.duration_since(*prev_at) >= std::time::Duration::from_secs(1),
        };
        if should_update {
            if let Some((prev_at, prev)) = &guard.0 {
                let dt = now.duration_since(*prev_at).as_secs_f64();
                if dt >= 0.5 {
                    let mut next_rates = std::collections::HashMap::new();
                    for (dev, (r_cur, w_cur, io_cur)) in &curr {
                        if let Some((r_prev, w_prev, io_prev)) = prev.get(dev) {
                            let r_mb_s = ((r_cur.saturating_sub(*r_prev) as f64 * 512.0)
                                / (1024.0 * 1024.0))
                                / dt;
                            let w_mb_s = ((w_cur.saturating_sub(*w_prev) as f64 * 512.0)
                                / (1024.0 * 1024.0))
                                / dt;
                            let util_pct = ((io_cur.saturating_sub(*io_prev) as f64)
                                / (dt * 1000.0)
                                * 100.0)
                                .clamp(0.0, 100.0);
                            next_rates.insert(
                                dev.clone(),
                                (
                                    (r_mb_s * 10.0).round() / 10.0,
                                    (w_mb_s * 10.0).round() / 10.0,
                                    (util_pct * 10.0).round() / 10.0,
                                ),
                            );
                        }
                    }
                    guard.1 = next_rates;
                }
            }
            guard.0 = Some((now, curr));
        }
        guard.1.clone()
    } else {
        std::collections::HashMap::new()
    };

    let mut disks: Vec<DiskTelemetry> = Vec::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let db_dev = current_runtime_db_path()
            .and_then(|p| std::fs::metadata(&p).ok().or_else(|| p.parent().and_then(|d| std::fs::metadata(d).ok())))
            .map(|m| m.dev());
        let raw_mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        let mut candidates = parse_proc_mounts_local(&raw_mounts);
        // Prefer root `/` and shortest mount points first when deduplicating bind mounts by `st_dev`.
        candidates.sort_by(|a, b| {
            let a_root = a.1 == "/";
            let b_root = b.1 == "/";
            b_root
                .cmp(&a_root)
                .then_with(|| a.1.len().cmp(&b.1.len()))
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut seen_st_devs = std::collections::HashSet::new();
        let gb = 1024.0 * 1024.0 * 1024.0;
        for (dev_path, mount_point, fs_type) in candidates {
            let Ok(meta) = std::fs::metadata(&mount_point) else {
                continue;
            };
            let st_dev = meta.dev();
            if !seen_st_devs.insert(st_dev) {
                continue;
            }
            let Ok(c_mount) = std::ffi::CString::new(mount_point.as_str()) else {
                continue;
            };
            let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::statvfs(c_mount.as_ptr(), &mut stat) };
            if rc != 0 || stat.f_blocks == 0 {
                continue;
            }
            let frsize = if stat.f_frsize > 0 {
                stat.f_frsize as u64
            } else {
                stat.f_bsize as u64
            };
            let total_bytes = (stat.f_blocks as u64).saturating_mul(frsize);
            let avail_bytes = (stat.f_bavail as u64).saturating_mul(frsize);
            let used_bytes = total_bytes.saturating_sub(avail_bytes);
            let total_gb = ((total_bytes as f64 / gb) * 10.0).round() / 10.0;
            let used_gb = ((used_bytes as f64 / gb) * 10.0).round() / 10.0;
            let is_db_disk = db_dev == Some(st_dev);
            if total_gb < 1.0 && mount_point != "/" && !is_db_disk {
                continue;
            }
            let canonical_dev = std::fs::canonicalize(&dev_path)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
            let raw_dev_name = Path::new(&dev_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string());
            let rate = canonical_dev
                .as_deref()
                .and_then(|d| disk_rates.get(d))
                .or_else(|| {
                    canonical_dev
                        .as_deref()
                        .and_then(parent_block_device)
                        .and_then(|p| disk_rates.get(&p))
                })
                .or_else(|| raw_dev_name.as_deref().and_then(|d| disk_rates.get(d)))
                .copied();
            let display_dev = raw_dev_name.or(canonical_dev);
            disks.push(DiskTelemetry {
                mount_point,
                device: display_dev,
                fs_type: Some(fs_type),
                used_gb,
                total_gb,
                read_mb_s: rate.map(|r| r.0),
                write_mb_s: rate.map(|r| r.1),
                io_util_pct: rate.map(|r| r.2),
                is_db_disk,
            });
        }
    }

    let (disk_used_gb, disk_total_gb) = disks
        .iter()
        .find(|d| d.mount_point == "/")
        .or_else(|| disks.first())
        .map(|d| (Some(d.used_gb), Some(d.total_gb)))
        .unwrap_or_else(|| {
            #[cfg(unix)]
            {
                let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
                let c_root = std::ffi::CString::new("/").unwrap();
                let rc = unsafe { libc::statvfs(c_root.as_ptr(), &mut stat) };
                if rc == 0 && stat.f_blocks > 0 {
                    let frsize = if stat.f_frsize > 0 {
                        stat.f_frsize as u64
                    } else {
                        stat.f_bsize as u64
                    };
                    let total_bytes = (stat.f_blocks as u64).saturating_mul(frsize);
                    let avail_bytes = (stat.f_bavail as u64).saturating_mul(frsize);
                    let used_bytes = total_bytes.saturating_sub(avail_bytes);
                    let gb = 1024.0 * 1024.0 * 1024.0;
                    return (
                        Some(((used_bytes as f64 / gb) * 10.0).round() / 10.0),
                        Some(((total_bytes as f64 / gb) * 10.0).round() / 10.0),
                    );
                }
            }
            (None, None)
        });

    ComputeTelemetry {
        cpu_usage_pct,
        memory_used_mb,
        memory_total_mb,
        disk_used_gb,
        disk_total_gb,
        temperature_c: None,
        uptime_sec,
        active_vms: None,
        disks,
        io_pressure_avg10_pct,
        db_latency_ms: current_db_probe_latency_ms(),
        db_size_mb: current_db_size_mb(),
        event_loop_stall_ms: current_event_loop_stall_ms(),
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TailscaleSummary {
    pub installed: bool,
    pub active: bool,
    pub dns_name: Option<String>,
    pub ip: Option<String>,
    /// True ONLY when verified directly by the Tailscale CLI (`BackendState == "Running"`),
    /// NEVER via the CGNAT interface fallback (NET-R7-H1).
    #[serde(skip)]
    pub cli_verified: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NetbirdSummary {
    pub installed: bool,
    pub active: bool,
    pub fqdn: Option<String>,
    pub ip: Option<String>,
    pub management_url: Option<String>,
}

pub fn parse_netbird_status_output(raw: &str) -> NetbirdSummary {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return NetbirdSummary {
            installed: true,
            ..Default::default()
        };
    }

    // 1. Structured JSON from `netbird status --json`
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let ip = val
                .get("netbirdIp")
                .or_else(|| val.get("ip"))
                .and_then(|v| v.as_str())
                .map(|s| s.split('/').next().unwrap_or(s).trim().to_string())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("n/a"));
            let fqdn = val
                .get("fqdn")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().trim_end_matches('.').to_string())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("n/a"));
            let management_url = val
                .pointer("/management/url")
                .or_else(|| val.pointer("/managementState/url"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let mgmt_connected = val
                .pointer("/management/connected")
                .or_else(|| val.pointer("/managementState/connected"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            return NetbirdSummary {
                installed: true,
                active: mgmt_connected || ip.is_some(),
                fqdn,
                ip,
                management_url,
            };
        }
    }

    // 2. Plain text fallback from `netbird status`
    let mut ip: Option<String> = None;
    let mut fqdn: Option<String> = None;
    let mut management_url: Option<String> = None;
    let mut connected = false;
    for line in trimmed.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("NetBird IP:") {
            let clean = rest.trim().split('/').next().unwrap_or("").trim();
            if !clean.is_empty() && !clean.eq_ignore_ascii_case("n/a") {
                ip = Some(clean.to_string());
            }
        } else if let Some(rest) = l.strip_prefix("FQDN:") {
            let clean = rest.trim().trim_end_matches('.');
            if !clean.is_empty() && !clean.eq_ignore_ascii_case("n/a") {
                fqdn = Some(clean.to_string());
            }
        } else if let Some(rest) = l.strip_prefix("Management:") {
            let r = rest.trim();
            if r.to_ascii_lowercase().contains("connected")
                && !r.to_ascii_lowercase().contains("disconnected")
            {
                connected = true;
            }
            if let Some(idx) = r.find("https://").or_else(|| r.find("http://")) {
                let url = r[idx..]
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches([')', ',', ';']);
                if !url.is_empty() {
                    management_url = Some(url.to_string());
                }
            }
        }
    }
    NetbirdSummary {
        installed: true,
        active: connected || ip.is_some(),
        fqdn,
        ip,
        management_url,
    }
}

const MESH_SUMMARY_TTL: std::time::Duration = std::time::Duration::from_secs(45);
/// Short negative TTL when Tailscale/NetBird reports inactive so waking from sleep recovers in
/// seconds instead of stranding OIDC peers for 45–90 seconds.
const MESH_SUMMARY_NEGATIVE_TTL: std::time::Duration = std::time::Duration::from_secs(3);
const NETBIRD_NOT_INSTALLED_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const TAILSCALE_ERROR_GRACE: std::time::Duration = std::time::Duration::from_secs(120);
#[cfg(target_os = "windows")]
const SUBPROCESS_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(3000);
#[cfg(not(target_os = "windows"))]
const SUBPROCESS_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

struct CachedMeshSummary<T> {
    at: std::time::Instant,
    summary: T,
    refreshing: bool,
}

fn netbird_summary_cache() -> &'static std::sync::Mutex<Option<CachedMeshSummary<NetbirdSummary>>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedMeshSummary<NetbirdSummary>>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn netbird_detect_gate() -> &'static std::sync::Mutex<()> {
    static GATE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| std::sync::Mutex::new(()))
}

fn tailscale_summary_cache() -> &'static std::sync::Mutex<Option<CachedMeshSummary<TailscaleSummary>>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<Option<CachedMeshSummary<TailscaleSummary>>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn tailscale_detect_gate() -> &'static std::sync::Mutex<()> {
    static GATE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| std::sync::Mutex::new(()))
}

struct MeshRefreshGuard<T: 'static> {
    cache: &'static std::sync::Mutex<Option<CachedMeshSummary<T>>>,
    committed: bool,
}

impl<T: 'static> Drop for MeshRefreshGuard<T> {
    fn drop(&mut self) {
        if !self.committed {
            if let Ok(mut guard) = self.cache.lock() {
                if let Some(ref mut entry) = *guard {
                    entry.refreshing = false;
                }
            }
        }
    }
}

/// Run a short diagnostic CLI command with a hard wall-clock timeout while draining stdout/stderr
/// on helper threads so large outputs (e.g. `tailscale status --json`) never deadlock pipes.
fn run_command_with_timeout(
    bin: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::Read;

    let mut child = std::process::Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = out_handle.join().unwrap_or_default();
                let stderr = err_handle.join().unwrap_or_default();
                return Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!(
                            "command '{bin}' timed out after {}ms",
                            timeout.as_millis()
                        ),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
    }
}

fn spawn_background_probe(name: &str, job: impl FnOnce() + Send + 'static) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(job);
    } else {
        let _ = std::thread::Builder::new().name(name.into()).spawn(job);
    }
}

pub(crate) fn refresh_netbird_summary_sync() -> NetbirdSummary {
    let _gate = netbird_detect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev = netbird_summary_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|e| e.summary.clone()));
    let fresh = detect_netbird_summary_uncached();
    if let Ok(mut guard) = netbird_summary_cache().lock() {
        *guard = Some(CachedMeshSummary {
            at: std::time::Instant::now(),
            summary: fresh.clone(),
            refreshing: false,
        });
    }
    if fresh.active
        && prev.as_ref().map_or(true, |p| !p.active || p.ip != fresh.ip)
    {
        crate::net_routes::invalidate();
        crate::peer_federation::invalidate_peer_cache();
    }
    fresh
}

pub fn detect_netbird_summary() -> NetbirdSummary {
    let now = std::time::Instant::now();
    let mut spawn_bg = false;
    let cached = if let Ok(mut guard) = netbird_summary_cache().lock() {
        if let Some(ref mut entry) = *guard {
            let ttl = if entry.summary.installed {
                MESH_SUMMARY_TTL
            } else {
                NETBIRD_NOT_INSTALLED_TTL
            };
            if now.saturating_duration_since(entry.at) < ttl {
                return entry.summary.clone();
            }
            if !entry.refreshing {
                entry.refreshing = true;
                spawn_bg = true;
            }
            Some(entry.summary.clone())
        } else {
            None
        }
    } else {
        None
    };

    if let Some(stale) = cached {
        if spawn_bg {
            spawn_background_probe("mdt-netbird-probe", || {
                let mut guard = MeshRefreshGuard {
                    cache: netbird_summary_cache(),
                    committed: false,
                };
                let _ = refresh_netbird_summary_sync();
                guard.committed = true;
            });
        }
        return stale;
    }

    // Cold start: single-flight serialize with double-check so concurrent callers share one probe.
    let _gate = netbird_detect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Ok(guard) = netbird_summary_cache().lock() {
        if let Some(ref entry) = *guard {
            let ttl = if entry.summary.installed {
                MESH_SUMMARY_TTL
            } else {
                NETBIRD_NOT_INSTALLED_TTL
            };
            if entry.at.elapsed() < ttl {
                return entry.summary.clone();
            }
        }
    }
    let fresh = detect_netbird_summary_uncached();
    if let Ok(mut guard) = netbird_summary_cache().lock() {
        *guard = Some(CachedMeshSummary {
            at: std::time::Instant::now(),
            summary: fresh.clone(),
            refreshing: false,
        });
    }
    fresh
}

fn detect_netbird_summary_uncached() -> NetbirdSummary {
    let run_netbird = |args: &[&str]| -> std::io::Result<std::process::Output> {
        match run_command_with_timeout("netbird", args, SUBPROCESS_PROBE_TIMEOUT) {
            Ok(out) => Ok(out),
            Err(first_err) => {
                #[cfg(target_os = "windows")]
                let fallback = r"C:\Program Files\NetBird\netbird.exe";
                #[cfg(not(target_os = "windows"))]
                let fallback = "/mnt/c/Program Files/NetBird/netbird.exe";
                if Path::new(fallback).is_file() {
                    run_command_with_timeout(fallback, args, SUBPROCESS_PROBE_TIMEOUT)
                } else {
                    Err(first_err)
                }
            }
        }
    };

    let out = match run_netbird(&["status", "--json"]) {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return NetbirdSummary::default();
        }
        Err(_) => match run_netbird(&["status"]) {
            Ok(o) => o,
            Err(_) => return NetbirdSummary::default(),
        },
    };
    if !out.status.success() {
        // Retry plain `netbird status` for older CLI versions that don't support `--json`.
        if let Ok(plain) = run_netbird(&["status"]) {
            if plain.status.success() {
                return parse_netbird_status_output(&String::from_utf8_lossy(&plain.stdout));
            }
        }
        return NetbirdSummary {
            installed: true,
            ..Default::default()
        };
    }
    parse_netbird_status_output(&String::from_utf8_lossy(&out.stdout))
}

pub(crate) fn refresh_tailscale_summary_sync() -> TailscaleSummary {
    let _gate = tailscale_detect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let prev_cached = tailscale_summary_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|e| (e.at, e.summary.clone())));
    let (fresh, was_transient_cli_error) = detect_tailscale_summary_uncached();
    // On Windows/WSL, a transient `tailscale.exe status --json` error or lock must not immediately
    // wipe a recently confirmed active Tailscale tunnel (which would break OIDC peer federation).
    let effective = if was_transient_cli_error {
        if let Some((at, prev)) = prev_cached.as_ref() {
            if prev.active && now.saturating_duration_since(*at) < TAILSCALE_ERROR_GRACE {
                if let Ok(mut guard) = tailscale_summary_cache().lock() {
                    if let Some(ref mut entry) = *guard {
                        entry.refreshing = false;
                    }
                }
                return prev.clone();
            }
        }
        fresh
    } else {
        fresh
    };
    if let Ok(mut guard) = tailscale_summary_cache().lock() {
        *guard = Some(CachedMeshSummary {
            at: std::time::Instant::now(),
            summary: effective.clone(),
            refreshing: false,
        });
    }
    // Whenever Tailscale transitions from inactive -> active (or changes IP after wake),
    // invalidate cached mesh/peer routes immediately so OIDC peers reconnect without waiting 45s.
    if effective.active
        && prev_cached
            .as_ref()
            .map_or(true, |(_, p)| !p.active || p.ip != effective.ip)
    {
        crate::net_routes::invalidate();
        crate::peer_federation::invalidate_peer_cache();
    }
    effective
}

pub fn detect_tailscale_summary() -> TailscaleSummary {
    let now = std::time::Instant::now();
    let mut spawn_bg = false;
    let cached = if let Ok(mut guard) = tailscale_summary_cache().lock() {
        if let Some(ref mut entry) = *guard {
            let ttl = if entry.summary.active {
                MESH_SUMMARY_TTL
            } else {
                MESH_SUMMARY_NEGATIVE_TTL
            };
            if now.saturating_duration_since(entry.at) < ttl {
                return entry.summary.clone();
            }
            if !entry.refreshing {
                entry.refreshing = true;
                spawn_bg = true;
            }
            Some(entry.summary.clone())
        } else {
            None
        }
    } else {
        None
    };

    if let Some(stale) = cached {
        if spawn_bg {
            spawn_background_probe("mdt-tailscale-probe", || {
                let mut guard = MeshRefreshGuard {
                    cache: tailscale_summary_cache(),
                    committed: false,
                };
                let _ = refresh_tailscale_summary_sync();
                guard.committed = true;
            });
        }
        return stale;
    }

    // Cold start: single-flight serialize with double-check so concurrent callers share one probe.
    let _gate = tailscale_detect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Ok(guard) = tailscale_summary_cache().lock() {
        if let Some(ref entry) = *guard {
            let ttl = if entry.summary.active {
                MESH_SUMMARY_TTL
            } else {
                MESH_SUMMARY_NEGATIVE_TTL
            };
            if entry.at.elapsed() < ttl {
                return entry.summary.clone();
            }
        }
    }
    let (fresh, _) = detect_tailscale_summary_uncached();
    if let Ok(mut guard) = tailscale_summary_cache().lock() {
        *guard = Some(CachedMeshSummary {
            at: std::time::Instant::now(),
            summary: fresh.clone(),
            refreshing: false,
        });
    }
    fresh
}

fn detect_tailscale_summary_uncached() -> (TailscaleSummary, bool) {
    // `tailscale` on PATH first; then Homebrew (apps launched from Finder get a minimal PATH),
    // and on WSL2 the Windows host client. Never the Mac app binary
    // (/Applications/Tailscale.app/Contents/MacOS/Tailscale): run from a background process it
    // tries to launch a second GUI instead of acting as a CLI. On macOS, tunnel detection uses
    // the network interfaces instead (net_routes::list_interfaces).
    #[cfg(target_os = "windows")]
    let candidates: &[&str] = &["tailscale", r"C:\Program Files\Tailscale\tailscale.exe"];
    #[cfg(target_os = "macos")]
    let candidates: &[&str] = &[
        "tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let candidates: &[&str] = &[
        "tailscale",
        "/mnt/c/Program Files/Tailscale/tailscale.exe",
    ];

    let out = candidates
        .iter()
        .find_map(|bin| {
            // Skip explicit absolute paths that do not exist to avoid unnecessary spawn failures.
            if (bin.starts_with('/') || bin.contains('\\')) && !Path::new(bin).is_file() {
                return None;
            }
            run_command_with_timeout(bin, &["status", "--json"], SUBPROCESS_PROBE_TIMEOUT).ok()
        })
        .ok_or(());
    let Ok(out) = out else {
        // On macOS (App Store Tailscale) or Windows without CLI in PATH, fall back to detecting
        // an active Tailscale CGNAT IPv4 (`100.64.0.0/10`) directly from host network interfaces.
        if let Some(ts_ip) = detect_host_non_virtual_ipv4s()
            .into_iter()
            .find(|ip| is_tailscale_cgnat_ipv4(ip))
        {
            return (
                TailscaleSummary {
                    installed: true,
                    active: true,
                    dns_name: None,
                    ip: Some(ts_ip),
                    cli_verified: false,
                },
                false,
            );
        }
        return (TailscaleSummary::default(), true);
    };
    if !out.status.success() {
        return (
            TailscaleSummary {
                installed: true,
                ..Default::default()
            },
            true,
        );
    }
    let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) else {
        return (
            TailscaleSummary {
                installed: true,
                ..Default::default()
            },
            true,
        );
    };
    let backend_state = val
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let dns_name = val
        .pointer("/Self/DNSName")
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());
    let ip = val
        .pointer("/Self/TailscaleIPs")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .find(|s| !s.contains(':'))
                .map(String::from)
        });
    let cli_running = backend_state == "Running";
    (
        TailscaleSummary {
            installed: true,
            active: cli_running || ip.is_some(),
            dns_name,
            ip,
            cli_verified: cli_running,
        },
        false,
    )
}

/// Returns `true` for container, hypervisor, or local-only virtual bridge network interfaces
/// whose IPv4 gateways (`172.17–31.0.1`, `192.168.122.1`, etc.) are unreachable from remote
/// LAN/Tailscale clients and would otherwise flood endpoint racing with hanging `SYN_SENT` probes.
pub(crate) fn is_virtual_bridge_interface(iface: &str) -> bool {
    let name = iface.trim().to_ascii_lowercase();
    if name.is_empty() || name == "lo" {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "docker",
        "br-",
        "virbr",
        "veth",
        "cni",
        "flannel",
        "calico",
        "weave",
        "podman",
        "kube",
        "lxcbr",
        "lxdbr",
        "incusbr",
        "vboxnet",
        "vmnet",
        "tap",
        "dummy",
        "tunl",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Parse `ip -4 -o addr show scope global` output and return only IPv4 addresses bound to
/// non-virtual interfaces (physical NICs, bonds, Tailscale/NetBird meshes), excluding Docker,
/// libvirt, and link-local `169.254.x.x` addresses.
#[allow(dead_code)]
pub(crate) fn parse_non_virtual_lan_ipv4s(ip_addr_stdout: &str) -> Vec<String> {
    let mut ips = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in ip_addr_stdout.lines() {
        let mut parts = line.split_whitespace();
        let _idx = parts.next();
        let Some(raw_iface) = parts.next() else {
            continue;
        };
        // Strip VLAN/peer suffix (`eth0@if2` -> `eth0`) and trailing colon
        let iface = raw_iface
            .trim_end_matches(':')
            .split('@')
            .next()
            .unwrap_or(raw_iface);
        if is_virtual_bridge_interface(iface) {
            continue;
        }
        while let Some(tok) = parts.next() {
            if tok == "inet" {
                if let Some(cidr) = parts.next() {
                    let ip = cidr.split('/').next().unwrap_or(cidr).trim();
                    if ip.is_empty()
                        || ip.contains(':')
                        || ip.starts_with("127.")
                        || ip.starts_with("169.254.")
                    {
                        break;
                    }
                    if seen.insert(ip.to_string()) {
                        ips.push(ip.to_string());
                    }
                }
                break;
            }
        }
    }
    ips
}

/// Heuristic fallback filter used only when `ip -4 -o addr show` is unavailable (e.g. non-Linux).
pub(crate) fn is_likely_virtual_bridge_ip(ip: &str) -> bool {
    if ip.starts_with("169.254.") || ip == "192.168.122.1" {
        return true;
    }
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() == 4 && parts[0] == "172" && parts[2] == "0" && parts[3] == "1" {
        if let Ok(second) = parts[1].parse::<u8>() {
            if (17..=31).contains(&second) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when `url` targets a local container/hypervisor virtual bridge gateway
/// (`docker0`/`br-*` `172.17-31.0.1`, libvirt `virbr0` `192.168.122.1`, or link-local `169.254.x.x`).
pub(crate) fn is_likely_virtual_bridge_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    is_likely_virtual_bridge_ip(bare)
}

/// Drop virtual-bridge endpoint candidates whenever at least one real LAN/mesh/public endpoint exists.
pub(crate) fn prune_virtual_bridge_candidates(
    eps: Vec<InfraEndpointCandidate>,
) -> Vec<InfraEndpointCandidate> {
    let real: Vec<InfraEndpointCandidate> = eps
        .iter()
        .filter(|e| !is_likely_virtual_bridge_url(&e.url))
        .cloned()
        .collect();
    if real.is_empty() { eps } else { real }
}

fn env_tls_configured() -> bool {
    let cert_ok = std::env::var("METRODECK_TLS_CERT")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let key_ok = std::env::var("METRODECK_TLS_KEY")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    cert_ok && key_ok
}

fn state_tls_enabled(state: &AppState) -> bool {
    (state.config.tls_cert_path.is_some() && state.config.tls_key_path.is_some())
        || env_tls_configured()
}

pub(crate) fn is_tailscale_cgnat_ipv4(ip: &str) -> bool {
    ip.trim().parse::<std::net::Ipv4Addr>().is_ok_and(|v4| {
        crate::net_routes::in_cgnat(v4) && !crate::net_security::is_metadata_or_special_v4(v4)
    })
}

#[allow(dead_code)]
fn is_macos_ignored_interface(iface: &str) -> bool {
    let name = iface.trim().to_ascii_lowercase();
    if is_virtual_bridge_interface(&name) {
        return true;
    }
    const MAC_PREFIXES: &[&str] = &[
        "lo", "awdl", "llw", "anpi", "bridge", "gif", "stf", "ap", "xhc", "p2p",
    ];
    MAC_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Parse macOS/BSD `ifconfig` output and return global non-loopback IPv4 addresses (LAN `en*`
/// plus WireGuard/Tailscale/NetBird `utun*` CGNAT IPs), excluding virtual/bridge interfaces.
#[allow(dead_code)]
pub(crate) fn parse_ifconfig_non_virtual_ipv4s(stdout: &str) -> Vec<String> {
    let mut ips = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current_iface = String::new();
    for line in stdout.lines() {
        if !line.starts_with(char::is_whitespace) && !line.trim().is_empty() {
            if let Some((iface, _)) = line.split_once(':') {
                current_iface = iface.trim().to_string();
            }
            continue;
        }
        if current_iface.is_empty() || is_macos_ignored_interface(&current_iface) {
            continue;
        }
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("inet ") else {
            continue;
        };
        let Some(ip) = rest.split_whitespace().next() else {
            continue;
        };
        let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || is_likely_virtual_bridge_ip(ip) {
            continue;
        }
        if seen.insert(ip.to_string()) {
            ips.push(ip.to_string());
        }
    }
    ips
}

/// Parse Windows `ipconfig` output and return global non-loopback IPv4 addresses (LAN + Tailscale),
/// excluding virtual WSL/Docker/Hyper-V/VMware/VirtualBox switch adapters.
#[allow(dead_code)]
pub(crate) fn parse_ipconfig_non_virtual_ipv4s(stdout: &str) -> Vec<String> {
    let mut ips = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut skip_adapter = false;
    for line in stdout.lines() {
        if !line.starts_with(char::is_whitespace) && line.trim_end().ends_with(':') {
            let hdr = line.trim().to_ascii_lowercase();
            skip_adapter = hdr.contains("vethernet (wsl")
                || hdr.contains("vethernet (default switch")
                || hdr.contains("docker")
                || hdr.contains("vmware")
                || hdr.contains("virtualbox")
                || hdr.contains("loopback");
            continue;
        }
        if skip_adapter {
            continue;
        }
        let Some((left, right)) = line.split_once(':') else {
            continue;
        };
        let left_lc = left.to_ascii_lowercase();
        if !left_lc.contains("ipv4") && !left_lc.contains("ip address") && !left_lc.contains("ip-adres") {
            continue;
        }
        let candidate = right
            .trim()
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or("")
            .trim();
        let Ok(v4) = candidate.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if v4.is_loopback()
            || v4.is_link_local()
            || v4.is_unspecified()
            || is_likely_virtual_bridge_ip(candidate)
        {
            continue;
        }
        if seen.insert(candidate.to_string()) {
            ips.push(candidate.to_string());
        }
    }
    ips
}

/// Pure-Rust cross-platform default-route IPv4 probe (sends zero packets; works on macOS,
/// Windows, and Linux even when OS CLI tools are missing from Finder/service PATH).
pub(crate) fn detect_udp_default_route_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    if sock.connect("1.1.1.1:80").is_err() && sock.connect("8.8.8.8:80").is_err() {
        return None;
    }
    let std::net::IpAddr::V4(v4) = sock.local_addr().ok()?.ip() else {
        return None;
    };
    let s = v4.to_string();
    if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || is_likely_virtual_bridge_ip(&s) {
        return None;
    }
    Some(s)
}

const HOST_IPV4S_TTL: std::time::Duration = std::time::Duration::from_secs(45);
const LOCAL_ENDPOINTS_TTL: std::time::Duration = std::time::Duration::from_secs(30);

fn host_ipv4s_cache() -> &'static std::sync::Mutex<Option<(std::time::Instant, Vec<String>)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(std::time::Instant, Vec<String>)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn host_ipv4s_gate() -> &'static std::sync::Mutex<()> {
    static GATE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| std::sync::Mutex::new(()))
}

type LocalEndpointsCacheKey = (String, Option<String>, bool);
type LocalEndpointsCacheMap =
    std::collections::HashMap<LocalEndpointsCacheKey, (std::time::Instant, Vec<InfraEndpointCandidate>)>;

fn local_endpoints_cache() -> &'static std::sync::Mutex<LocalEndpointsCacheMap> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<LocalEndpointsCacheMap>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Cross-platform host non-loopback IPv4 discovery (Linux `ip`/`hostname -I`, macOS/BSD `ifconfig`,
/// Windows `ipconfig`, plus universal pure-Rust UDP default-route fallback), cached for 45s.
pub(crate) fn detect_host_non_virtual_ipv4s() -> Vec<String> {
    if let Ok(guard) = host_ipv4s_cache().lock() {
        if let Some((at, ref ips)) = *guard {
            if at.elapsed() < HOST_IPV4S_TTL {
                return ips.clone();
            }
        }
    }
    let _gate = host_ipv4s_gate().lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(guard) = host_ipv4s_cache().lock() {
        if let Some((at, ref ips)) = *guard {
            if at.elapsed() < HOST_IPV4S_TTL {
                return ips.clone();
            }
        }
    }
    let ips = detect_host_non_virtual_ipv4s_uncached();
    if let Ok(mut guard) = host_ipv4s_cache().lock() {
        *guard = Some((std::time::Instant::now(), ips.clone()));
    }
    ips
}

fn detect_host_non_virtual_ipv4s_uncached() -> Vec<String> {
    let mut discovered_ips: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    fn push_unique(
        discovered_ips: &mut Vec<String>,
        seen: &mut std::collections::HashSet<String>,
        ip: String,
    ) {
        if !ip.is_empty() && seen.insert(ip.clone()) {
            discovered_ips.push(ip);
        }
    }

    // 1. Linux: `ip -4 -o addr show scope global`
    #[cfg(target_os = "linux")]
    if let Ok(ip_cmd) = run_command_with_timeout(
        "ip",
        &["-4", "-o", "addr", "show", "scope", "global"],
        SUBPROCESS_PROBE_TIMEOUT,
    ) {
        if ip_cmd.status.success() {
            for ip in parse_non_virtual_lan_ipv4s(&String::from_utf8_lossy(&ip_cmd.stdout)) {
                push_unique(&mut discovered_ips, &mut seen, ip);
            }
        }
    }

    // 2. macOS / BSD: `/sbin/ifconfig` or `ifconfig` (discovers Wi-Fi/Ethernet + Tailscale `utun*`)
    #[cfg(all(unix, not(target_os = "linux")))]
    if discovered_ips.is_empty() {
        let ifcfg = run_command_with_timeout("/sbin/ifconfig", &[], SUBPROCESS_PROBE_TIMEOUT)
            .or_else(|_| run_command_with_timeout("ifconfig", &[], SUBPROCESS_PROBE_TIMEOUT));
        if let Ok(out_cmd) = ifcfg {
            if out_cmd.status.success() {
                for ip in parse_ifconfig_non_virtual_ipv4s(&String::from_utf8_lossy(&out_cmd.stdout)) {
                    push_unique(&mut discovered_ips, &mut seen, ip);
                }
            }
        }
    }

    // 3. Windows: `ipconfig` (discovers LAN + Tailscale adapters)
    #[cfg(target_os = "windows")]
    if discovered_ips.is_empty() {
        if let Ok(out_cmd) = run_command_with_timeout("ipconfig", &[], SUBPROCESS_PROBE_TIMEOUT) {
            if out_cmd.status.success() {
                for ip in parse_ipconfig_non_virtual_ipv4s(&String::from_utf8_lossy(&out_cmd.stdout)) {
                    push_unique(&mut discovered_ips, &mut seen, ip);
                }
            }
        }
    }

    // 4. Legacy Linux fallback: `hostname -I`
    #[cfg(target_os = "linux")]
    if discovered_ips.is_empty() {
        if let Ok(out_cmd) =
            run_command_with_timeout("hostname", &["-I"], SUBPROCESS_PROBE_TIMEOUT)
        {
            if out_cmd.status.success() {
                let raw_ips: Vec<String> = String::from_utf8_lossy(&out_cmd.stdout)
                    .split_whitespace()
                    .filter(|ip| !ip.contains(':') && !ip.starts_with("127.") && !ip.starts_with("169.254."))
                    .map(String::from)
                    .collect();
                let non_bridge: Vec<String> = raw_ips
                    .iter()
                    .filter(|ip| !is_likely_virtual_bridge_ip(ip))
                    .cloned()
                    .collect();
                for ip in if non_bridge.is_empty() { raw_ips } else { non_bridge } {
                    push_unique(&mut discovered_ips, &mut seen, ip);
                }
            }
        }
    }

    // 5. Universal pure-Rust UDP default-route IPv4 fallback (guarantees primary LAN IP on all OSes)
    if let Some(primary) = detect_udp_default_route_ipv4() {
        push_unique(&mut discovered_ips, &mut seen, primary);
    }

    discovered_ips
}

pub fn detect_local_endpoints_with_tls(
    bind_addr: &str,
    public_url: Option<&str>,
    tls_enabled: bool,
) -> Vec<InfraEndpointCandidate> {
    let cache_key: LocalEndpointsCacheKey = (
        bind_addr.trim().to_string(),
        public_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string()),
        tls_enabled,
    );
    if let Ok(guard) = local_endpoints_cache().lock() {
        if let Some((at, eps)) = guard.get(&cache_key) {
            if at.elapsed() < LOCAL_ENDPOINTS_TTL {
                return eps.clone();
            }
        }
    }

    let port = bind_addr.rsplit(':').next().unwrap_or("8420");
    let scheme = if tls_enabled { "https" } else { "http" };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // 1. Cross-platform LAN & mesh IPv4 addresses (Linux `ip`, macOS `ifconfig`, Windows `ipconfig`, UDP fallback)
    let discovered_ips = detect_host_non_virtual_ipv4s();
    for ip in discovered_ips {
        let is_tailnet = is_tailscale_cgnat_ipv4(&ip);
        let url = format!("{scheme}://{ip}:{port}");
        if seen.insert(url.clone()) {
            out.push(InfraEndpointCandidate {
                kind: if is_tailnet {
                    InfraEndpointKind::Tailscale
                } else {
                    InfraEndpointKind::Lan
                },
                url,
                priority: if is_tailnet { 22 } else { 10 },
            });
        }
    }

    // 2. Tailscale MagicDNS & 100.x IP (priority 20-22, zero open ports!)
    let ts = detect_tailscale_summary();
    let nb = detect_netbird_summary();
    if let Some(dns) = ts.dns_name {
        let url = format!("{scheme}://{dns}:{port}");
        if seen.insert(url.clone()) {
            out.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url,
                priority: 20,
            });
        }
    }
    if let Some(ip) = ts.ip {
        let url = format!("{scheme}://{ip}:{port}");
        if seen.insert(url.clone()) {
            out.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url,
                priority: 22,
            });
        }
    }

    // 2b. NetBird WireGuard mesh FQDN & 100.x IP (priority 20-22, zero open ports!)
    if let Some(fqdn) = nb.fqdn {
        let url = format!("{scheme}://{fqdn}:{port}");
        if seen.insert(url.clone()) {
            out.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url,
                priority: 20,
            });
        }
    }
    if let Some(ip) = nb.ip {
        let url = format!("{scheme}://{ip}:{port}");
        // If interface enumeration already classified this NetBird IP as Tailscale (100.x), re-tag it as Netbird.
        if let Some(existing) = out.iter_mut().find(|e| e.url == url) {
            existing.kind = InfraEndpointKind::Netbird;
            existing.priority = 22;
        } else if seen.insert(url.clone()) {
            out.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url,
                priority: 22,
            });
        }
    }

    // 3. Explicit Public URL (priority 30)
    if let Some(pub_u) = public_url.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = pub_u.trim_end_matches('/').to_string();
        if seen.insert(clean.clone()) {
            out.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Public,
                url: clean,
                priority: 30,
            });
        }
    }

    // 4. Localhost fallback (priority 90)
    let local = format!("{scheme}://127.0.0.1:{port}");
    if seen.insert(local.clone()) {
        out.push(InfraEndpointCandidate {
            kind: InfraEndpointKind::Localhost,
            url: local,
            priority: 90,
        });
    }

    out.sort_by_key(|e| e.priority);
    if let Ok(mut guard) = local_endpoints_cache().lock() {
        let now = std::time::Instant::now();
        guard.retain(|_, (at, _)| now.saturating_duration_since(*at) < LOCAL_ENDPOINTS_TTL);
        if guard.len() >= 16 && !guard.contains_key(&cache_key) {
            guard.clear();
        }
        guard.insert(cache_key, (now, out.clone()));
    }
    out
}

pub fn detect_local_endpoints(
    bind_addr: &str,
    public_url: Option<&str>,
) -> Vec<InfraEndpointCandidate> {
    detect_local_endpoints_with_tls(bind_addr, public_url, env_tls_configured())
}

pub fn detect_local_urls(bind_addr: &str) -> Vec<String> {
    detect_local_endpoints(bind_addr, None)
        .into_iter()
        .map(|e| e.url)
        .collect()
}

/// Derive OIDC Infra settings directly from the signed-in Setup Account (Google / GitLab / OIDC)
/// so the user's single OIDC login authenticates both Setup Sync and all their Infras!
pub fn resolve_account_oidc_settings(state: &AppState) -> Option<InfraOidcSettings> {
    let profile = crate::account_sync::get_or_init_profile(state);
    let primary = profile
        .linked_accounts
        .iter()
        .find(|a| a.is_primary)
        .or_else(|| profile.linked_accounts.first())?;

    let issuer_url = primary
        .oidc_issuer_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| match primary.provider {
            SyncIdentityProvider::Google => "https://accounts.google.com".into(),
            SyncIdentityProvider::Gitlab => "https://gitlab.com".into(),
            SyncIdentityProvider::Github => "https://token.actions.githubusercontent.com".into(),
            SyncIdentityProvider::Oidc | SyncIdentityProvider::Local => {
                std::env::var("AE_OIDC_ISSUER_URL")
                    .unwrap_or_else(|_| "https://accounts.google.com".into())
            }
        });
    let client_id = primary
        .oidc_client_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| match primary.provider {
            SyncIdentityProvider::Google => std::env::var("AE_GOOGLE_CLIENT_ID")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some(crate::auth::DEFAULT_METRODECK_GOOGLE_CLIENT_ID.to_string())),
            SyncIdentityProvider::Gitlab => std::env::var("AE_GITLAB_CLIENT_ID").ok(),
            _ => std::env::var("AE_OIDC_CLIENT_ID").ok(),
        })
        .unwrap_or_else(|| crate::auth::DEFAULT_METRODECK_GOOGLE_CLIENT_ID.to_string());

    let mut allowed_subjects = Vec::new();
    let mut allowed_emails = Vec::new();
    for acct in &profile.linked_accounts {
        if !acct.subject.trim().is_empty() && !allowed_subjects.contains(&acct.subject) {
            allowed_subjects.push(acct.subject.clone());
        }
        if let Some(em) = acct.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let em_s = em.to_string();
            if !allowed_emails.contains(&em_s) {
                allowed_emails.push(em_s);
            }
        }
    }

    Some(InfraOidcSettings {
        issuer_url,
        client_id,
        audience: None,
        admin_groups: Vec::new(),
        admin_subjects: allowed_subjects.clone(),
        admin_emails: allowed_emails.clone(),
        allowed_subjects,
        allowed_emails,
        trusted_providers: Vec::new(),
        allow_github_oauth: false,
    })
}

pub(crate) fn shell_single_quote(s: &str) -> Result<String, String> {
    if s.contains('\0') || s.contains('\r') || s.contains('\n') {
        return Err("shell argument contains disallowed control/newline characters".into());
    }
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}

pub(crate) fn validate_ssh_target(target: &str) -> Result<&str, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("ssh target cannot be empty".into());
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "invalid ssh target '{trimmed}': must not start with '-'"
        ));
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | ':' | '[' | ']'))
    }) {
        return Err(format!(
            "invalid ssh target '{trimmed}': contains disallowed whitespace or shell metacharacters"
        ));
    }
    if let Some((user, host)) = trimmed.split_once('@') {
        if user.is_empty() || host.is_empty() || user.starts_with('-') || host.starts_with('-') {
            return Err(format!("invalid ssh target '{trimmed}': malformed user@host"));
        }
        if host.contains('@') {
            return Err(format!("invalid ssh target '{trimmed}': multiple '@' characters"));
        }
    }
    Ok(trimmed)
}

fn format_oidc_cli_args(oidc: Option<&InfraOidcSettings>) -> Result<String, String> {
    let Some(o) = oidc else {
        return Ok(String::new());
    };
    let mut parts = Vec::new();
    if !o.issuer_url.trim().is_empty() {
        parts.push(format!("--oidc-issuer {}", shell_single_quote(o.issuer_url.trim())?));
    }
    if !o.client_id.trim().is_empty() {
        parts.push(format!("--oidc-client-id {}", shell_single_quote(o.client_id.trim())?));
    }
    for sub in &o.admin_subjects {
        if !sub.trim().is_empty() {
            parts.push(format!("--oidc-admin-sub {}", shell_single_quote(sub.trim())?));
        }
    }
    for em in &o.admin_emails {
        if !em.trim().is_empty() {
            parts.push(format!("--oidc-admin-email {}", shell_single_quote(em.trim())?));
        }
    }
    for sub in &o.allowed_subjects {
        if !sub.trim().is_empty() {
            parts.push(format!("--oidc-allowed-sub {}", shell_single_quote(sub.trim())?));
        }
    }
    for em in &o.allowed_emails {
        if !em.trim().is_empty() {
            parts.push(format!("--oidc-allowed-email {}", shell_single_quote(em.trim())?));
        }
    }
    if parts.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(" {}", parts.join(" ")))
    }
}

fn firewall_port_commands(port: &str) -> Value {
    json!({
        "port": port,
        "windows_powershell": format!("New-NetFirewallRule -DisplayName 'MetroDeck Machine ({port})' -Direction Inbound -Protocol TCP -LocalPort {port} -Action Allow"),
        "linux_ufw": format!("sudo ufw allow {port}/tcp"),
        "linux_firewalld": format!("sudo firewall-cmd --permanent --add-port={port}/tcp && sudo firewall-cmd --reload"),
    })
}

// -----------------------------------------------------------------------------
// 1-Button "Host this PC as Infra" Control API (`/api/v1/local-infra`)
// -----------------------------------------------------------------------------

const LOCAL_MACHINE_INFRA_ID_KEY: &str = "local_machine_infra_id";
const LOCAL_INFRA_EXPLICITLY_DISABLED_KEY: &str = "local_infra_explicitly_disabled";

pub fn get_local_infra_config(state: &AppState) -> LocalHostInfraConfig {
    state
        .store
        .get_system_setting::<LocalHostInfraConfig>(LOCAL_INFRA_SETTING_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn is_loopback_endpoint_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let clean = host.trim_start_matches('[').trim_end_matches(']');
    clean.eq_ignore_ascii_case("localhost") || clean == "127.0.0.1" || clean == "::1"
}

fn detect_os_hostname_raw() -> Option<String> {
    if let Some(ts_dns) = detect_tailscale_summary().dns_name {
        let short = ts_dns.split('.').next().unwrap_or("").trim();
        if !short.is_empty() {
            return Some(short.to_string());
        }
    }
    for env_key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(v) = std::env::var(env_key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.split('.').next().unwrap_or(trimmed).to_string());
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.split('.').next().unwrap_or(trimmed).to_string());
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.split('.').next().unwrap_or(trimmed).to_string());
            }
        }
    }
    None
}

pub fn detect_local_machine_display_name() -> String {
    detect_os_hostname_raw().unwrap_or_else(|| {
        if cfg!(target_os = "macos") {
            "Mac".into()
        } else if cfg!(target_os = "windows") {
            "Windows PC".into()
        } else {
            "Linux Machine".into()
        }
    })
}

fn slugify_machine_id_part(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 20 {
            break;
        }
    }
    let clean = slug.trim_matches('-').to_string();
    if clean.is_empty() {
        "machine".into()
    } else {
        clean
    }
}

/// Stable, unique ManagedInfra ID representing *this* machine when synced to other same-account
/// machines (never `"local-pc"`, so Mac and PC never collide in Direct Machines or Collab election).
pub fn get_or_create_local_machine_infra_id(state: &AppState) -> String {
    if let Ok(Some(existing)) = state
        .store
        .get_system_setting::<String>(LOCAL_MACHINE_INFRA_ID_KEY)
    {
        let trimmed = existing.trim();
        if !trimmed.is_empty() && trimmed != "local-pc" {
            return trimmed.to_string();
        }
    }
    let host_slug = slugify_machine_id_part(&detect_local_machine_display_name());
    let suffix = uuid::Uuid::now_v7().simple().to_string();
    let id = format!("host-{host_slug}-{}", &suffix[..8]);
    let _ = state
        .store
        .set_system_setting(LOCAL_MACHINE_INFRA_ID_KEY, &id);
    id
}

fn collect_infra_non_loopback_hosts(infra: &ManagedInfraSpec) -> std::collections::HashSet<String> {
    let mut hosts = std::collections::HashSet::new();
    if let Some(h) = extract_non_loopback_host(&infra.endpoint) {
        hosts.insert(h);
    }
    for ep in &infra.endpoints {
        if let Some(h) = extract_non_loopback_host(&ep.url) {
            hosts.insert(h);
        }
    }
    if let Some(ep) = infra.metadata.get("daemon_endpoint") {
        if let Some(h) = extract_non_loopback_host(ep) {
            hosts.insert(h);
        }
    }
    if let Some(eps) = infra.metadata.get("daemon_endpoints") {
        for raw in eps.split(',') {
            if let Some(h) = extract_non_loopback_host(raw) {
                hosts.insert(h);
            }
        }
    }
    hosts
}

/// Returns `true` when `infra` represents *this* machine (either the local-only `"local-pc"` alias,
/// this machine's unique shareable `host-<machine_id>` record, or a standalone control-plane record
/// whose non-loopback LAN/Tailscale endpoints match this daemon's own `local_host_infra_config`).
pub fn is_self_machine_infra(state: &AppState, infra: &ManagedInfraSpec) -> bool {
    if infra.id == "local-pc" || infra.mode == ManagedInfraMode::LocalHosted {
        return true;
    }
    if let Ok(Some(self_id)) = state
        .store
        .get_system_setting::<String>(LOCAL_MACHINE_INFRA_ID_KEY)
    {
        if !self_id.trim().is_empty() && infra.id == self_id.trim() {
            return true;
        }
    }
    let local_cfg = get_local_infra_config(state);
    if local_cfg.enabled {
        let mut self_hosts = std::collections::HashSet::new();
        if let Some(pub_url) = local_cfg.public_url.as_deref() {
            if let Some(h) = extract_non_loopback_host(pub_url) {
                self_hosts.insert(h);
            }
        }
        for ep in &local_cfg.endpoints {
            if let Some(h) = extract_non_loopback_host(&ep.url) {
                self_hosts.insert(h);
            }
        }
        if !self_hosts.is_empty() {
            let infra_hosts = collect_infra_non_loopback_hosts(infra);
            if infra_hosts.iter().any(|h| self_hosts.contains(h)) {
                return true;
            }
        }
    }
    false
}

fn select_primary_hosted_url(
    cfg: &LocalHostInfraConfig,
    endpoints: &[InfraEndpointCandidate],
) -> String {
    cfg.public_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if cfg.connectivity == InfraConnectivityMode::Netbird {
                endpoints
                    .iter()
                    .find(|e| e.kind == InfraEndpointKind::Netbird)
                    .map(|e| e.url.clone())
            } else {
                None
            }
        })
        .or_else(|| {
            endpoints
                .iter()
                .find(|e| {
                    e.kind == InfraEndpointKind::Tailscale || e.kind == InfraEndpointKind::Netbird
                })
                .map(|e| e.url.clone())
        })
        .or_else(|| {
            endpoints
                .iter()
                .find(|e| e.kind == InfraEndpointKind::Lan)
                .map(|e| e.url.clone())
        })
        .or_else(|| endpoints.first().map(|e| e.url.clone()))
        .unwrap_or_else(|| "http://127.0.0.1:8420".into())
}

fn extract_non_loopback_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let host = if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        parsed.host_str().map(|s| s.to_string())
    } else {
        // Handle bare `user@host`, `user@host:port`, `host:port`, or `[ipv6]:port`
        let after_at = trimmed.rsplit_once('@').map(|(_, h)| h).unwrap_or(trimmed);
        let before_path = after_at.split('/').next().unwrap_or(after_at).trim();
        if before_path.starts_with('[') {
            before_path
                .strip_prefix('[')
                .and_then(|s| s.split(']').next())
                .map(|s| s.to_string())
        } else if before_path.matches(':').count() == 1 {
            before_path.split(':').next().map(|s| s.to_string())
        } else {
            Some(before_path.to_string())
        }
    }?;
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean.is_empty()
        || clean == "localhost"
        || clean == "127.0.0.1"
        || clean == "::1"
        || clean == "0.0.0.0"
        || clean == "::"
        || clean.starts_with("127.")
    {
        return None;
    }
    Some(clean)
}

fn delete_and_tombstone_managed_infra(state: &AppState, infra_id: &str) -> bool {
    if state.store.get_managed_infra(infra_id).is_err() {
        return false;
    }
    let _ = state.store.delete_managed_infra(infra_id);
    let mut tombstones = state
        .store
        .get_system_setting::<std::collections::BTreeMap<String, chrono::DateTime<Utc>>>(
            "sync_tombstones",
        )
        .ok()
        .flatten()
        .unwrap_or_default();
    tombstones.insert(infra_id.to_string(), Utc::now());
    let _ = state
        .store
        .set_system_setting("sync_tombstones", &tombstones);
    true
}

pub(crate) fn is_raw_ip_or_url_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return true;
    }
    let host_part = trimmed
        .rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()))
        .map(|(h, _)| h)
        .unwrap_or(trimmed);
    let stripped_suffix = host_part
        .split([' ', '-', '_', '·'])
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let core = if stripped_suffix.len() == 2
        && matches!(
            stripped_suffix[1].to_ascii_lowercase().as_str(),
            "tailscale" | "netbird" | "lan" | "local" | "vpn" | "host" | "node" | "peer" | "http" | "https"
        ) {
        stripped_suffix[0]
    } else {
        host_part
    };
    let octets: Vec<&str> = core.split('.').collect();
    if (1..=4).contains(&octets.len())
        && octets
            .iter()
            .all(|o| !o.is_empty() && o.len() <= 3 && o.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    let unbracketed = core.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.contains(':')
        && unbracketed
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':')
    {
        return true;
    }
    false
}

fn collect_comparable_hosts_for_infra(inf: &ManagedInfraSpec) -> Vec<String> {
    let mut hosts = std::collections::BTreeSet::new();
    if let Some(h) = extract_non_loopback_host(&inf.endpoint) {
        hosts.insert(h);
    }
    for ep in &inf.endpoints {
        if let Some(h) = extract_non_loopback_host(&ep.url) {
            hosts.insert(h);
        }
    }
    for key in ["daemon_endpoint", "public_url", "tailscale_dns", "tailscale_ip", "lan_ip"] {
        if let Some(val) = inf.metadata.get(key) {
            if let Some(h) = extract_non_loopback_host(val) {
                hosts.insert(h);
            }
        }
    }
    if let Some(list) = inf.metadata.get("daemon_endpoints") {
        for part in list.split([',', ';', '\n']) {
            if let Some(h) = extract_non_loopback_host(part) {
                hosts.insert(h);
            }
        }
    }
    hosts.into_iter().collect()
}

fn merge_endpoint_candidate_lists(
    lists: Vec<Vec<InfraEndpointCandidate>>,
) -> Vec<InfraEndpointCandidate> {
    let mut by_url: std::collections::BTreeMap<String, InfraEndpointCandidate> =
        std::collections::BTreeMap::new();
    for list in lists {
        for ep in list {
            let clean = ep.url.trim().trim_end_matches('/').to_string();
            if clean.is_empty() {
                continue;
            }
            let key = clean.to_ascii_lowercase();
            by_url
                .entry(key)
                .and_modify(|existing| {
                    if ep.priority < existing.priority {
                        existing.priority = ep.priority;
                        existing.kind = ep.kind;
                    }
                })
                .or_insert(InfraEndpointCandidate {
                    kind: ep.kind,
                    url: clean,
                    priority: ep.priority,
                });
        }
    }
    let mut out = prune_virtual_bridge_candidates(by_url.into_values().collect());
    out.sort_by_key(|e| e.priority);
    out
}

fn endpoint_kind_from_url(url: &str) -> InfraEndpointKind {
    match classify_endpoint_transport(url) {
        "tailscale" => InfraEndpointKind::Tailscale,
        "netbird" => InfraEndpointKind::Netbird,
        "localhost" => InfraEndpointKind::Localhost,
        "public" => InfraEndpointKind::Public,
        _ => InfraEndpointKind::Lan,
    }
}

fn infer_friendly_machine_name(
    current: &str,
    metadata: &std::collections::BTreeMap<String, String>,
    primary_endpoint: &str,
    endpoints: &[InfraEndpointCandidate],
) -> String {
    if !is_raw_ip_or_url_name(current) {
        return current.trim().to_string();
    }
    for key in ["node_name", "hostname"] {
        if let Some(val) = metadata.get(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !is_raw_ip_or_url_name(trimmed) {
                return trimmed.to_string();
            }
        }
    }
    for url in std::iter::once(primary_endpoint).chain(endpoints.iter().map(|e| e.url.as_str())) {
        let assessed = crate::net_routes::assess_sync(url);
        if assessed.mesh.is_some() {
            if let Ok(parsed) = reqwest::Url::parse(url) {
                if let Some(host) = parsed.host_str() {
                    if !is_raw_ip_or_url_name(host) {
                        if let Some(first) = host.split('.').next().map(str::trim) {
                            if !first.is_empty() && !is_raw_ip_or_url_name(first) {
                                return first.to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    current.trim().to_string()
}

fn score_consolidation_candidate(inf: &ManagedInfraSpec, self_machine_id: &str) -> i32 {
    let mut score = 0i32;
    if inf.id == self_machine_id {
        score += 500;
    }
    if !is_raw_ip_or_url_name(&inf.name) {
        score += 200;
    }
    if inf.id.starts_with("host-") {
        score += 50;
    }
    match inf.health {
        HealthState::Healthy => score += 30,
        HealthState::Warning => score += 15,
        HealthState::Offline | HealthState::Critical | HealthState::Unknown => {}
    }
    if inf.auth_mode == InfraAuthMode::Oidc {
        score += 15;
    }
    if inf.endpoints.iter().any(|e| {
        matches!(
            e.kind,
            InfraEndpointKind::Tailscale | InfraEndpointKind::Netbird
        )
    }) {
        score += 15;
    }
    if inf.endpoint.contains(":8420") {
        score += 10;
    }
    score += (inf.endpoints.len().min(10)) as i32;
    score
}

/// Consolidate duplicate `ManagedInfraSpec` rows in SQLite that represent the same physical
/// machine (sharing a canonical `machine_infra_id` or a non-virtual, non-loopback LAN/Tailscale
/// IP/hostname — e.g. a legacy `"192"` migration row alongside `"homelab"`).
///
/// Merges all unique endpoints into the canonical record, rewrites any project `default_infra_id`
/// and `infra_bindings` references, and tombstones dropped duplicate IDs so Cloud Sync propagates
/// the cleanup to every device.
pub fn consolidate_duplicate_managed_infras(state: &AppState) -> usize {
    let Ok(all_infras) = state.store.list_managed_infras() else {
        return 0;
    };
    let self_machine_id = get_or_create_local_machine_infra_id(state);

    let mut groups: Vec<(std::collections::HashSet<String>, Vec<ManagedInfraSpec>)> = Vec::new();
    for inf in all_infras {
        if inf.id == "local-pc" || inf.mode == ManagedInfraMode::LocalHosted {
            continue;
        }
        let mut keys: Vec<String> = collect_comparable_hosts_for_infra(&inf);
        if let Some(mid) = inf
            .metadata
            .get("machine_infra_id")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "local-pc")
        {
            keys.push(format!("mid:{mid}"));
        }
        if inf.id.starts_with("host-") {
            keys.push(format!("mid:{}", inf.id));
        }

        if keys.is_empty() {
            groups.push((std::collections::HashSet::new(), vec![inf]));
            continue;
        }

        let mut matching: Vec<usize> = Vec::new();
        for (idx, (key_set, _)) in groups.iter().enumerate() {
            if keys.iter().any(|k| key_set.contains(k)) {
                matching.push(idx);
            }
        }
        if matching.is_empty() {
            groups.push((keys.into_iter().collect(), vec![inf]));
        } else {
            let first = matching[0];
            groups[first].1.push(inf);
            for k in keys {
                groups[first].0.insert(k);
            }
            for &extra_idx in matching[1..].iter().rev() {
                let (other_keys, other_items) = groups.remove(extra_idx);
                groups[first].0.extend(other_keys);
                groups[first].1.extend(other_items);
            }
        }
    }

    let mut id_rewrites: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut consolidated = 0usize;

    for (_, mut items) in groups {
        if items.len() == 1 {
            let mut single = items.remove(0);
            let upgraded = infer_friendly_machine_name(
                &single.name,
                &single.metadata,
                &single.endpoint,
                &single.endpoints,
            );
            if upgraded != single.name {
                single.name = upgraded;
                single.updated_at = Utc::now();
                if state.store.upsert_managed_infra(single).is_ok() {
                    consolidated += 1;
                }
            }
            continue;
        }

        items.sort_by(|a, b| {
            let sa = score_consolidation_candidate(a, &self_machine_id);
            let sb = score_consolidation_candidate(b, &self_machine_id);
            sb.cmp(&sa).then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        let mut winner = items.remove(0);
        let mut endpoint_lists = vec![winner.endpoints.clone()];
        if !winner.endpoint.trim().is_empty() {
            endpoint_lists.push(vec![InfraEndpointCandidate {
                kind: endpoint_kind_from_url(&winner.endpoint),
                url: winner.endpoint.clone(),
                priority: 15,
            }]);
        }

        for loser in items {
            endpoint_lists.push(loser.endpoints.clone());
            if !loser.endpoint.trim().is_empty() {
                endpoint_lists.push(vec![InfraEndpointCandidate {
                    kind: endpoint_kind_from_url(&loser.endpoint),
                    url: loser.endpoint.clone(),
                    priority: 25,
                }]);
            }
            for tag in loser.tags {
                if !winner.tags.contains(&tag) {
                    winner.tags.push(tag);
                }
            }
            for (k, v) in loser.metadata {
                winner.metadata.entry(k).or_insert(v);
            }
            id_rewrites.insert(loser.id.clone(), winner.id.clone());
            if delete_and_tombstone_managed_infra(state, &loser.id) {
                consolidated += 1;
            }
        }

        winner.endpoints = merge_endpoint_candidate_lists(endpoint_lists);
        let upgraded_name = infer_friendly_machine_name(
            &winner.name,
            &winner.metadata,
            &winner.endpoint,
            &winner.endpoints,
        );
        if !upgraded_name.is_empty() {
            winner.name = upgraded_name;
        }
        winner.updated_at = Utc::now();
        let _ = state.store.upsert_managed_infra(winner);
    }

    if !id_rewrites.is_empty() {
        if let Ok(projects) = state.store.list_projects() {
            for mut proj in projects {
                let mut proj_changed = false;
                if let Some(ref def_id) = proj.default_infra_id {
                    if let Some(target_id) = id_rewrites.get(def_id) {
                        proj.default_infra_id = Some(target_id.clone());
                        proj_changed = true;
                    }
                }
                let mut seen_bindings = std::collections::HashSet::new();
                let mut new_bindings = Vec::with_capacity(proj.infra_bindings.len());
                for mut b in proj.infra_bindings.drain(..) {
                    if let Some(target_id) = id_rewrites.get(&b.infra_id) {
                        b.infra_id = target_id.clone();
                        if b.label.as_deref().map(is_raw_ip_or_url_name).unwrap_or(false) {
                            b.label = None;
                        }
                        proj_changed = true;
                    }
                    if seen_bindings.insert(b.infra_id.clone()) {
                        new_bindings.push(b);
                    } else {
                        proj_changed = true;
                    }
                }
                proj.infra_bindings = new_bindings;
                if proj_changed {
                    proj.updated_at = Utc::now();
                    let _ = state.store.update_project(proj);
                }
            }
        }
    }

    if consolidated > 0 {
        tracing::info!(
            consolidated = consolidated,
            rewrites = id_rewrites.len(),
            "consolidated duplicate managed_infra records into canonical machine entries"
        );
        crate::storage_sync::mark_storage_dirty("infra_consolidate_duplicates");
    }
    consolidated
}

/// Returns an existing explicitly registered (non-`auto_hosted_peer`) `ManagedInfraSpec` that
/// already represents *this* machine (e.g. a `ControlPlane` `"Homelab"` record sharing this
/// server's LAN/Tailscale/public IP or hostname). When present, we must NOT create a duplicate
/// `host-<hostname>-<8hex>` auto-peer record that would shadow `"Homelab"` in session grouping.
pub(crate) fn find_existing_explicit_self_infra(
    state: &AppState,
    machine_id: &str,
    shareable_endpoints: &[InfraEndpointCandidate],
    public_url: Option<&str>,
) -> Option<ManagedInfraSpec> {
    let mut local_hosts = std::collections::HashSet::new();
    for ep in shareable_endpoints {
        if let Some(h) = extract_non_loopback_host(&ep.url) {
            local_hosts.insert(h);
        }
    }
    if let Some(pub_url) = public_url {
        if let Some(h) = extract_non_loopback_host(pub_url) {
            local_hosts.insert(h);
        }
    }
    if local_hosts.is_empty() {
        return None;
    }

    let infras = state.store.list_managed_infras().ok()?;
    let mut best: Option<(u8, ManagedInfraSpec)> = None;
    for inf in infras {
        if inf.id == "local-pc" || inf.id == machine_id || inf.mode == ManagedInfraMode::LocalHosted
        {
            continue;
        }
        let is_auto_peer = inf
            .metadata
            .get("auto_hosted_peer")
            .map(String::as_str)
            == Some("true")
            || inf.tags.iter().any(|t| t == "auto_peer");
        if is_auto_peer {
            continue;
        }

        let mut candidate_hosts = Vec::new();
        if let Some(h) = extract_non_loopback_host(&inf.endpoint) {
            candidate_hosts.push(h);
        }
        for ep in &inf.endpoints {
            if let Some(h) = extract_non_loopback_host(&ep.url) {
                candidate_hosts.push(h);
            }
        }
        for key in ["daemon_endpoint", "public_url", "tailscale_dns"] {
            if let Some(val) = inf.metadata.get(key) {
                if let Some(h) = extract_non_loopback_host(val) {
                    candidate_hosts.push(h);
                }
            }
        }
        if let Some(list) = inf.metadata.get("daemon_endpoints") {
            for part in list.split([',', ';', '\n']) {
                if let Some(h) = extract_non_loopback_host(part) {
                    candidate_hosts.push(h);
                }
            }
        }
        if let Some(ref ssh) = inf.ssh_target {
            if let Some(h) = extract_non_loopback_host(ssh) {
                candidate_hosts.push(h);
            }
        }

        if candidate_hosts.iter().any(|h| local_hosts.contains(h)) {
            let rank = if inf.mode == ManagedInfraMode::ControlPlane {
                0
            } else {
                1
            };
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, inf));
            }
        }
    }
    best.map(|(_, inf)| inf)
}

fn is_loopback_bind_addr_str(bind_addr: &str) -> bool {
    let trimmed = bind_addr.trim();
    if trimmed.is_empty() {
        return true;
    }
    let host = if trimmed.starts_with('[') {
        trimmed
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    is_loopback_host_str(&host.to_ascii_lowercase())
}

/// Encrypted kind of route (HTTPS / mesh), for choosing which own address to advertise first.
fn is_oidc_safe_endpoint_url(raw: &str) -> bool {
    crate::net_routes::is_encrypted_route_hint(raw)
}

fn merge_explicit_self_daemon_endpoints(
    explicit_self: &mut ManagedInfraSpec,
    shareable_endpoints: &[InfraEndpointCandidate],
    shareable_primary: &str,
) -> bool {
    let mut changed = false;

    // 1. Keep `metadata.daemon_endpoint` populated — and automatically upgrade a plaintext LAN URL
    //    (e.g. `http://192.168.77.95:8420`) to a Tailscale/HTTPS primary URL when available so
    //    remote OIDC clients (Mac/PC) can authenticate without hitting plaintext LAN refusal.
    let current_primary = explicit_self
        .metadata
        .get("daemon_endpoint")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let should_update_primary = match current_primary {
        None => !shareable_primary.trim().is_empty(),
        Some(cur) => {
            !is_oidc_safe_endpoint_url(cur)
                && is_oidc_safe_endpoint_url(shareable_primary)
                && cur != shareable_primary.trim()
        }
    };
    if should_update_primary {
        explicit_self
            .metadata
            .insert("daemon_endpoint".into(), shareable_primary.trim().to_string());
        changed = true;
    }

    // 2. Always advertise ALL non-loopback daemon endpoints (Tailscale MagicDNS, Tailscale IP,
    //    NetBird, Public HTTPS, LAN) in `metadata.daemon_endpoints` so peer federation and
    //    auto-collab on Macs/PCs always see Tailscale/HTTPS routes alongside LAN.
    let mut merged: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push_unique = |raw: &str| {
        let clean = raw.trim().trim_end_matches('/');
        if clean.is_empty() || is_loopback_endpoint_url(clean) {
            return;
        }
        let key = clean.to_ascii_lowercase();
        if seen.insert(key) {
            merged.push(clean.to_string());
        }
    };

    push_unique(shareable_primary);
    for ep in shareable_endpoints {
        if is_oidc_safe_endpoint_url(&ep.url) {
            push_unique(&ep.url);
        }
    }
    for ep in shareable_endpoints {
        push_unique(&ep.url);
    }
    if let Some(existing_list) = explicit_self.metadata.get("daemon_endpoints").cloned() {
        for part in existing_list.split([',', ';', '\n']) {
            push_unique(part);
        }
    }
    if let Some(existing_single) = explicit_self.metadata.get("daemon_endpoint").cloned() {
        push_unique(&existing_single);
    }

    if !merged.is_empty() {
        let joined = merged.join(",");
        if explicit_self
            .metadata
            .get("daemon_endpoints")
            .map(String::as_str)
            != Some(joined.as_str())
        {
            explicit_self
                .metadata
                .insert("daemon_endpoints".into(), joined);
            changed = true;
        }
    }
    changed
}

fn managed_infra_material_fingerprint(spec: &ManagedInfraSpec) -> Option<serde_json::Value> {
    let mut val = serde_json::to_value(spec).ok()?;
    if let Some(obj) = val.as_object_mut() {
        obj.remove("last_seen_at");
        obj.remove("updated_at");
        obj.remove("created_at");
    }
    Some(val)
}

/// Returns `true` when `next` differs from `existing` on any meaningful field (ignoring routine
/// `last_seen_at` / `updated_at` / `created_at` heartbeat ticks). Prevents the 30-second health
/// watcher from flooding SQLite and SSE with no-op `infra.managed_upserted` events.
pub(crate) fn managed_infra_materially_changed(
    existing: Option<&ManagedInfraSpec>,
    next: &ManagedInfraSpec,
) -> bool {
    let Some(prev) = existing else {
        return true;
    };
    managed_infra_material_fingerprint(prev) != managed_infra_material_fingerprint(next)
}

fn extract_probed_version(info: &Value) -> Option<String> {
    let raw = info
        .get("version")
        .or_else(|| info.get("new_version"))
        .or_else(|| info.get("current_version"))
        .and_then(|v| v.as_str())?
        .trim();
    let stripped = raw.trim_start_matches('v').trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

fn sync_explicit_self_version(explicit_self: &mut ManagedInfraSpec) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    if explicit_self.version.as_deref() != Some(current) {
        explicit_self.version = Some(current.to_string());
        true
    } else {
        false
    }
}

/// Keep both the local-only `"local-pc"` alias AND this machine's unique shareable peer record
/// (`host-<machine_id>`) up to date in SQLite so other same-account machines automatically see this
/// computer in Direct Machines and auto-elect it for realtime collaboration.
pub fn upsert_local_hosted_infra_records(
    state: &AppState,
    cfg: &LocalHostInfraConfig,
) -> (String, Vec<InfraEndpointCandidate>, String) {
    let machine_id = get_or_create_local_machine_infra_id(state);
    let endpoints = detect_local_endpoints_with_tls(
        &cfg.bind_addr,
        cfg.public_url.as_deref(),
        state_tls_enabled(state),
    );
    let primary_url = select_primary_hosted_url(cfg, &endpoints);

    if !cfg.enabled {
        // Remove our shareable peer record and tombstone it so peers stop targeting a machine
        // whose owner explicitly turned off hosting.
        let _ = delete_and_tombstone_managed_infra(state, &machine_id);
        // Even when desktop local-hosting is off, a dedicated server daemon (e.g. Homelab
        // listening on `0.0.0.0:8420`) should still keep its explicit ManagedInfra record's
        // `daemon_endpoint` / `daemon_endpoints` fresh with Tailscale & HTTPS routes.
        let shareable_endpoints: Vec<InfraEndpointCandidate> = endpoints
            .iter()
            .filter(|e| !is_loopback_endpoint_url(&e.url))
            .cloned()
            .collect();
        if !shareable_endpoints.is_empty() && !is_loopback_bind_addr_str(&state.config.bind_addr) {
            let shareable_primary = select_primary_hosted_url(cfg, &shareable_endpoints);
            if let Some(mut explicit_self) = find_existing_explicit_self_infra(
                state,
                &machine_id,
                &shareable_endpoints,
                cfg.public_url.as_deref(),
            ) {
                let eps_changed = merge_explicit_self_daemon_endpoints(
                    &mut explicit_self,
                    &shareable_endpoints,
                    &shareable_primary,
                );
                let ver_changed = sync_explicit_self_version(&mut explicit_self);
                if eps_changed || ver_changed {
                    explicit_self.updated_at = Utc::now();
                    let _ = state.store.upsert_managed_infra(explicit_self);
                    crate::storage_sync::mark_storage_dirty("explicit_self_daemon_endpoints");
                }
            }
        }
        return (machine_id, endpoints, primary_url);
    }

    let now = Utc::now();
    let display_name = detect_local_machine_display_name();

    // 1. Local-only `"local-pc"` alias (never exported to cloud sync; used by local compute/auth APIs)
    let existing_local = state.store.get_managed_infra("local-pc").ok();
    let local_spec = ManagedInfraSpec {
        id: "local-pc".into(),
        name: existing_local
            .as_ref()
            .map(|e| e.name.clone())
            .unwrap_or_else(|| display_name.clone()),
        mode: ManagedInfraMode::LocalHosted,
        endpoint: primary_url.clone(),
        endpoints: endpoints.clone(),
        connectivity: cfg.connectivity,
        auth_mode: cfg.auth_mode,
        oidc: cfg.oidc.clone(),
        allocation_mode: SessionAllocationMode::SharedHost,
        drivers: vec!["local".into(), "tmux".into()],
        has_credentials: cfg.auth_mode == InfraAuthMode::PairingToken,
        health: HealthState::Healthy,
        version: Some(env!("CARGO_PKG_VERSION").into()),
        last_seen_at: Some(now),
        setup_state: Some(InfraSetupState::Ready),
        setup_error: None,
        setup_steps: Vec::new(),
        last_setup_at: existing_local.as_ref().and_then(|e| e.last_setup_at),
        strict_mode: existing_local.as_ref().map(|e| e.strict_mode).unwrap_or(false),
        ssh_target: existing_local.as_ref().and_then(|e| e.ssh_target.clone()),
        ssh_port: existing_local.as_ref().and_then(|e| e.ssh_port),
        ssh_secret_id: existing_local.as_ref().and_then(|e| e.ssh_secret_id.clone()),
        compute_policy: cfg.compute_policy.clone(),
        tags: vec!["local".into(), "host".into()],
        metadata: Default::default(),
        created_at: existing_local.as_ref().map(|e| e.created_at).unwrap_or(now),
        updated_at: now,
    };
    if managed_infra_materially_changed(existing_local.as_ref(), &local_spec) {
        let _ = state.store.upsert_managed_infra(local_spec);
    }

    // 2. Unique shareable peer Direct Machine record (`host-<machine_id>`) — ONLY non-loopback
    //    endpoints so another machine on the same account never mistakenly probes its own localhost!
    let shareable_endpoints: Vec<InfraEndpointCandidate> = endpoints
        .iter()
        .filter(|e| !is_loopback_endpoint_url(&e.url))
        .cloned()
        .collect();
    if !shareable_endpoints.is_empty() {
        let shareable_primary = select_primary_hosted_url(cfg, &shareable_endpoints);
        // If this machine is ALREADY registered as an explicit / ControlPlane infra (e.g.
        // `"Homelab"`), do NOT create a duplicate `host-<hostname>-<hex>` peer record that would
        // shadow its friendly name in session grouping and Direct Machines. Instead, delete and
        // tombstone any stale duplicate `machine_id` record and advertise this daemon's `:8420`
        // URL on the explicit ControlPlane record if missing.
        if let Some(mut explicit_self) = find_existing_explicit_self_infra(
            state,
            &machine_id,
            &shareable_endpoints,
            cfg.public_url.as_deref(),
        ) {
            let _ = delete_and_tombstone_managed_infra(state, &machine_id);
            let eps_changed = merge_explicit_self_daemon_endpoints(
                &mut explicit_self,
                &shareable_endpoints,
                &shareable_primary,
            );
            let ver_changed = sync_explicit_self_version(&mut explicit_self);
            if eps_changed || ver_changed {
                explicit_self.updated_at = now;
                let _ = state.store.upsert_managed_infra(explicit_self);
                crate::storage_sync::mark_storage_dirty("explicit_self_daemon_endpoints");
            }
            return (machine_id, endpoints, primary_url);
        }

        let existing_peer = state.store.get_managed_infra(&machine_id).ok();
        let mut metadata = existing_peer
            .as_ref()
            .map(|e| e.metadata.clone())
            .unwrap_or_default();
        metadata.insert("local_machine_id".into(), machine_id.clone());
        metadata.insert("auto_hosted_peer".into(), "true".into());
        metadata.insert("hosted_by".into(), "desktop".into());
        metadata.insert("os".into(), std::env::consts::OS.into());
        let peer_name = existing_peer
            .as_ref()
            .map(|e| e.name.clone())
            .filter(|n| !n.trim().is_empty() && n != "Local PC (Hosted Infra)")
            .unwrap_or_else(|| display_name.clone());
        let peer_spec = ManagedInfraSpec {
            id: machine_id.clone(),
            name: peer_name,
            mode: ManagedInfraMode::HostNode,
            endpoint: shareable_primary,
            endpoints: shareable_endpoints,
            connectivity: cfg.connectivity,
            auth_mode: cfg.auth_mode,
            oidc: cfg.oidc.clone(),
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into(), "tmux".into()],
            has_credentials: cfg.auth_mode == InfraAuthMode::PairingToken,
            health: HealthState::Healthy,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: Vec::new(),
            last_setup_at: existing_peer.as_ref().and_then(|e| e.last_setup_at),
            strict_mode: existing_peer.as_ref().map(|e| e.strict_mode).unwrap_or(false),
            ssh_target: existing_peer.as_ref().and_then(|e| e.ssh_target.clone()),
            ssh_port: existing_peer.as_ref().and_then(|e| e.ssh_port),
            ssh_secret_id: existing_peer.as_ref().and_then(|e| e.ssh_secret_id.clone()),
            compute_policy: cfg.compute_policy.clone(),
            tags: vec!["desktop".into(), "auto_peer".into(), std::env::consts::OS.into()],
            metadata,
            created_at: existing_peer.as_ref().map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };
        if managed_infra_materially_changed(existing_peer.as_ref(), &peer_spec) {
            let _ = state.store.upsert_managed_infra(peer_spec);
        }
    }

    (machine_id, endpoints, primary_url)
}

/// Automatically enable strict OIDC-authenticated Local Hosting & peer Direct Machine publishing
/// when the operator signs into a MetroDeck OIDC account (e.g. Google), unless they explicitly
/// turned off Local Hosting or engaged the Kill Switch / Paused compute availability.
pub fn ensure_auto_local_hosting_for_account(state: &AppState) -> bool {
    let explicitly_disabled = state
        .store
        .get_system_setting::<bool>(LOCAL_INFRA_EXPLICITLY_DISABLED_KEY)
        .ok()
        .flatten()
        .unwrap_or(false);
    if explicitly_disabled {
        return false;
    }

    let mut cfg = get_local_infra_config(state);
    if cfg.compute_policy.kill_switch_engaged
        || cfg.compute_policy.compute_mode == metrodeck_protocol::HostComputeMode::Paused
    {
        return false;
    }

    let Some(acct_oidc) = resolve_account_oidc_settings(state) else {
        // Still keep existing enabled local hosting records + peer listener reconciled.
        if cfg.enabled && cfg.auth_mode != InfraAuthMode::Disabled {
            let _ = upsert_local_hosted_infra_records(state, &cfg);
            state.peer_listener.reconcile(state);
        }
        return false;
    };

    let mut changed = false;
    if !cfg.enabled {
        cfg.enabled = true;
        cfg.auth_mode = InfraAuthMode::Oidc;
        cfg.oidc = Some(acct_oidc.clone());
        changed = true;
    } else if cfg.auth_mode == InfraAuthMode::Disabled {
        // Never allow an enabled desktop peer listener to run unauthenticated; upgrade to account OIDC.
        cfg.auth_mode = InfraAuthMode::Oidc;
        cfg.oidc = Some(acct_oidc.clone());
        changed = true;
    } else if cfg.auth_mode == InfraAuthMode::Oidc {
        // Keep OIDC allowlist & Google client_id fresh when account profile updates.
        let needs_oidc_refresh = cfg
            .oidc
            .as_ref()
            .is_none_or(|o| o.client_id == "metrodeck-client" || o.allowed_emails != acct_oidc.allowed_emails || o.allowed_subjects != acct_oidc.allowed_subjects);
        if needs_oidc_refresh {
            cfg.oidc = Some(acct_oidc);
            changed = true;
        }
    }

    let endpoints = detect_local_endpoints_with_tls(
        &cfg.bind_addr,
        cfg.public_url.as_deref(),
        state_tls_enabled(state),
    );
    if cfg.endpoints != endpoints {
        cfg.endpoints = endpoints;
        changed = true;
    }

    if changed {
        cfg.updated_at = Utc::now();
        let _ = state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &cfg);
    }

    let machine_id = get_or_create_local_machine_infra_id(state);
    let had_peer_record = state.store.get_managed_infra(&machine_id).is_ok();
    let _ = upsert_local_hosted_infra_records(state, &cfg);
    let has_peer_record = state.store.get_managed_infra(&machine_id).is_ok();
    let peer_record_changed = had_peer_record != has_peer_record;
    let consolidated = consolidate_duplicate_managed_infras(state);
    state.peer_listener.reconcile(state);
    if changed || peer_record_changed || consolidated > 0 {
        crate::storage_sync::mark_storage_dirty("local_infra_auto_host");
    }
    changed || peer_record_changed || consolidated > 0
}

#[derive(Debug, Deserialize)]
pub struct UpdateLocalInfraRequest {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub auth_mode: Option<InfraAuthMode>,
    /// Auto-configure OIDC using the user's signed-in Setup Account (e.g. Google OIDC)!
    #[serde(default)]
    pub use_account_oidc: bool,
    #[serde(default)]
    pub connectivity: Option<InfraConnectivityMode>,
    #[serde(default)]
    pub bind_addr: Option<String>,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub oidc: Option<InfraOidcSettings>,
    #[serde(default)]
    pub monitoring_enabled: Option<bool>,
    #[serde(default)]
    pub ups_policy_enabled: Option<bool>,
    #[serde(default)]
    pub rotate_token: bool,
}

pub async fn api_get_local_infra(
    State(state): State<AppState>,
) -> Json<Value> {
    let mut cfg = get_local_infra_config(&state);
    let bind_addr = cfg.bind_addr.clone();
    let public_url = cfg.public_url.clone();
    let tls_enabled = state_tls_enabled(&state);
    let (endpoints, ts, nb, telemetry) = tokio::task::spawn_blocking(move || {
        let endpoints = detect_local_endpoints_with_tls(
            &bind_addr,
            public_url.as_deref(),
            tls_enabled,
        );
        let ts = detect_tailscale_summary();
        let nb = detect_netbird_summary();
        let telemetry = collect_local_compute_telemetry();
        (endpoints, ts, nb, telemetry)
    })
    .await
    .unwrap_or_else(|_| {
        (
            Vec::new(),
            TailscaleSummary::default(),
            NetbirdSummary::default(),
            ComputeTelemetry::default(),
        )
    });
    let urls: Vec<String> = endpoints.iter().map(|e| e.url.clone()).collect();
    cfg.endpoints = endpoints.clone();
    let port = cfg.bind_addr.rsplit(':').next().unwrap_or("8420");
    let machine_infra_id = get_or_create_local_machine_infra_id(&state);
    let peer_listener_urls = state.peer_listener.active_urls();
    let update_signal = crate::updater::current_update_signal();
    Json(json!({
        "ok": true,
        "config": cfg,
        "machine_infra_id": machine_infra_id,
        "peer_listener_urls": peer_listener_urls,
        "peer_listener_active": !peer_listener_urls.is_empty(),
        "detected_urls": urls,
        "endpoints": endpoints,
        "tailscale": ts,
        "netbird": nb,
        "firewall_help": firewall_port_commands(port),
        "account_oidc_available": resolve_account_oidc_settings(&state).is_some(),
        "telemetry": telemetry,
        "active_sessions": state.store.list_agent_sessions().map(|v| v.len()).unwrap_or(0),
        "updating": update_signal.is_some(),
        "update_state": update_signal.as_ref().map(|u| u.state.as_str()),
        "update_message": update_signal.as_ref().and_then(|u| u.message.as_deref()),
        "update_target_version": update_signal.as_ref().and_then(|u| u.target_version.as_deref()),
        "update_started_at": update_signal.as_ref().and_then(|u| u.started_at.as_deref()),
    }))
}

pub async fn api_update_local_infra(
    State(state): State<AppState>,
    Json(req): Json<UpdateLocalInfraRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cfg = get_local_infra_config(&state);
    if let Some(enabled) = req.enabled {
        cfg.enabled = enabled;
        let _ = state
            .store
            .set_system_setting(LOCAL_INFRA_EXPLICITLY_DISABLED_KEY, &(!enabled));
    }
    if let Some(mode) = req.auth_mode {
        cfg.auth_mode = mode;
    }
    if let Some(conn) = req.connectivity {
        cfg.connectivity = conn;
    }
    if let Some(bind) = req.bind_addr {
        let trimmed = bind.trim();
        if !trimmed.is_empty() {
            cfg.bind_addr = trimmed.to_string();
        }
    }
    if let Some(pub_url) = req.public_url {
        let t = pub_url.trim().to_string();
        cfg.public_url = if t.is_empty() { None } else { Some(t) };
    }
    if req.use_account_oidc {
        if let Some(acct_oidc) = resolve_account_oidc_settings(&state) {
            cfg.auth_mode = InfraAuthMode::Oidc;
            cfg.oidc = Some(acct_oidc);
        }
    } else if let Some(oidc) = req.oidc {
        cfg.oidc = Some(oidc);
    }
    // Fail closed when enabling local hosting without an explicit auth mode: prefer account OIDC,
    // otherwise fall back to a vaulted PairingToken so the peer listener is never unauthenticated.
    if cfg.enabled && cfg.auth_mode == InfraAuthMode::Disabled && req.auth_mode.is_none() {
        if let Some(acct_oidc) = resolve_account_oidc_settings(&state) {
            cfg.auth_mode = InfraAuthMode::Oidc;
            cfg.oidc = Some(acct_oidc);
        } else {
            cfg.auth_mode = InfraAuthMode::PairingToken;
        }
    }
    if let Some(m) = req.monitoring_enabled {
        cfg.monitoring_enabled = m;
    }
    if let Some(u) = req.ups_policy_enabled {
        cfg.ups_policy_enabled = u;
    }

    let mut fresh_token: Option<String> = None;
    if cfg.enabled && cfg.auth_mode == InfraAuthMode::PairingToken {
        let (tok, hint) = load_or_generate_local_pairing_token(&state, req.rotate_token)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))))?;
        cfg.pairing_token_hint = Some(hint);
        if req.rotate_token || req.enabled == Some(true) {
            fresh_token = Some(tok);
        }
    }

    let endpoints = detect_local_endpoints_with_tls(
        &cfg.bind_addr,
        cfg.public_url.as_deref(),
        state_tls_enabled(&state),
    );
    let urls: Vec<String> = endpoints.iter().map(|e| e.url.clone()).collect();
    cfg.endpoints = endpoints.clone();
    cfg.updated_at = Utc::now();

    state
        .store
        .set_system_setting(LOCAL_INFRA_SETTING_KEY, &cfg)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    let _ = state.store.append_event(
        "local_infra.updated",
        Some("local-pc-infra".into()),
        None,
        serde_json::to_value(&cfg).unwrap_or(Value::Null),
    );

    // Sync local-pc alias + unique shareable peer record (`host-<machine_id>`) and reconcile the
    // live non-loopback peer listener immediately (no daemon restart required).
    let (machine_infra_id, endpoints, primary_url) =
        upsert_local_hosted_infra_records(&state, &cfg);
    state.peer_listener.reconcile(&state);
    crate::storage_sync::mark_storage_dirty("local_infra_updated");
    let peer_listener_urls = state.peer_listener.active_urls();

    let port = cfg.bind_addr.rsplit(':').next().unwrap_or("8420");
    Ok(Json(json!({
        "ok": true,
        "config": cfg,
        "machine_infra_id": machine_infra_id,
        "peer_listener_urls": peer_listener_urls,
        "peer_listener_active": !peer_listener_urls.is_empty(),
        "detected_urls": urls,
        "endpoints": endpoints,
        "tailscale": detect_tailscale_summary(),
        "netbird": detect_netbird_summary(),
        "firewall_help": firewall_port_commands(port),
        "account_oidc_available": resolve_account_oidc_settings(&state).is_some(),
        "pairing_url": primary_url,
        "pairing_token": fresh_token,
    })))
}

// -----------------------------------------------------------------------------
// Embedded `/infra/v1/*` Protocol Endpoints (same wire contract as `ae-infra`!)
// -----------------------------------------------------------------------------

pub(crate) async fn check_local_infra_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<String, (StatusCode, Json<Value>)> {
    if state.config.headless {
        // Headless Standalone Machines (`metrodeck-daemon --headless`) always expose embedded
        // `/infra/v1/*` endpoints to callers already authenticated by `daemon_auth_middleware`.
        return Ok(if state.config.auth_mode == InfraAuthMode::Disabled {
            "shared".into()
        } else {
            "owner".into()
        });
    }
    let cfg = get_local_infra_config(state);
    if !cfg.enabled {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "Local PC Infra hosting is disabled. Enable 'Host this PC as Infra' in Settings -> Infra."
            })),
        ));
    }
    match cfg.auth_mode {
        InfraAuthMode::Disabled => Ok("shared".into()),
        InfraAuthMode::PairingToken => {
            let expected = std::fs::read_to_string(local_infra_token_path(state))
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let provided = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim)
                .unwrap_or("");
            if !expected.is_empty()
                && crate::auth::constant_time_eq(provided.as_bytes(), expected.as_bytes())
            {
                Ok("owner".into())
            } else {
                Err((
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "ok": false, "error": "invalid or missing Infra pairing token" })),
                ))
            }
        }
        InfraAuthMode::Oidc => {
            let provided = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim)
                .unwrap_or("");
            if provided.is_empty() {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "ok": false, "error": "OIDC bearer token required" })),
                ));
            }
            let Some(ref oidc) = cfg.oidc else {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "ok": false, "error": "OIDC configuration missing for Local PC Infra" })),
                ));
            };
            let extra_audiences = if oidc.client_id.trim().is_empty() {
                Vec::new()
            } else {
                vec![oidc.client_id.trim().to_string()]
            };
            crate::auth::verify_oidc_bearer_token(
                provided,
                &oidc.issuer_url,
                &oidc.allowed_subjects,
                &oidc.allowed_emails,
                &extra_audiences,
            )
            .await
            .map_err(|(status, msg)| (status, Json(json!({ "ok": false, "error": msg }))))
        }
    }
}

/// `GET /infra/v1/info` — Public discovery endpoint for unified `metrodeck-daemon`
/// (both Desktop Local Hosting and headless Standalone Machines).
/// Never exposes private OIDC allowlists (`allowed_subjects`, `allowed_emails`).
pub async fn infra_v1_info(State(state): State<AppState>) -> Json<Value> {
    let cfg = get_local_infra_config(&state);
    let effective_bind = if state.config.headless {
        state.config.bind_addr.as_str()
    } else {
        cfg.bind_addr.as_str()
    };
    let endpoints = detect_local_endpoints_with_tls(
        effective_bind,
        cfg.public_url.as_deref(),
        state_tls_enabled(&state),
    );
    let effective_auth_mode = if state.config.auth_mode != InfraAuthMode::Disabled {
        state.config.auth_mode
    } else {
        cfg.auth_mode
    };
    let oidc_issuer = cfg
        .oidc
        .as_ref()
        .map(|o| o.issuer_url.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            state
                .config
                .oidc_issuer
                .clone()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            if effective_auth_mode == InfraAuthMode::Oidc {
                Some("https://accounts.google.com".to_string())
            } else {
                None
            }
        });
    let oidc_client_id = cfg
        .oidc
        .as_ref()
        .map(|o| o.client_id.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| state.config.oidc_audiences.first().cloned());
    let public_oidc = oidc_issuer.as_ref().map(|issuer| {
        json!({
            "issuer_url": issuer,
            "client_id": oidc_client_id.clone().unwrap_or_default(),
        })
    });
    let machine_name = if state.config.headless {
        detect_os_hostname_raw().unwrap_or_else(|| "Standalone Machine (MetroDeck)".to_string())
    } else {
        "Local PC (MetroDeck Hosted Machine)".to_string()
    };
    let effective_mode = if state.config.headless {
        "host_node"
    } else {
        "local_hosted"
    };
    let update_cfg = crate::updater::load_update_config(&state);
    Json(json!({
        "ok": true,
        "id": if state.config.headless { state.instance_id.as_str() } else { "local-pc" },
        "service": "metrodeck-daemon",
        "headless": state.config.headless,
        "name": machine_name,
        "mode": effective_mode,
        "enabled": state.config.headless || cfg.enabled,
        "auth_mode": effective_auth_mode,
        "connectivity": cfg.connectivity,
        "endpoints": endpoints,
        "oidc": public_oidc,
        "oidc_issuer": oidc_issuer,
        "oidc_client_id": oidc_client_id,
        "allocation_mode": "shared_host",
        "drivers": ["local", "tmux"],
        "version": env!("CARGO_PKG_VERSION"),
        "protocol_version": "infra/v1",
        "auto_update_enabled": update_cfg.auto_sync_to_client_version || update_cfg.auto_apply,
        "allow_client_ping_update": update_cfg.auto_sync_to_client_version,
    }))
}

/// `GET /infra/v1/telemetry` — Local host metrics matching standalone `ae-infra`.
/// Auth-guarded (`check_local_infra_auth`), so this is also where the daemon publishes its live
/// updating signal (`updating`, `update_state`, `update_message`, `update_target_version`).
pub async fn infra_v1_telemetry(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let tenant = check_local_infra_auth(&state, &headers).await?;
    let compute = tokio::task::spawn_blocking(collect_local_compute_telemetry)
        .await
        .unwrap_or_default();
    let sessions = state.store.list_agent_sessions().unwrap_or_default();
    let update_signal = crate::updater::current_update_signal();
    Ok(Json(json!({
        "ok": true,
        "tenant_id": tenant,
        "health": "healthy",
        "compute": compute,
        "active_sessions": sessions.len(),
        "updating": update_signal.is_some(),
        "update_state": update_signal.as_ref().map(|u| u.state.as_str()),
        "update_message": update_signal.as_ref().and_then(|u| u.message.as_deref()),
        "update_target_version": update_signal.as_ref().and_then(|u| u.target_version.as_deref()),
        "update_started_at": update_signal.as_ref().and_then(|u| u.started_at.as_deref()),
        "observed_at": Utc::now().to_rfc3339(),
    })))
}

/// `GET /infra/v1/environments` — Lists local agent environments for remote clients.
pub async fn infra_v1_environments(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let tenant = check_local_infra_auth(&state, &headers).await?;
    let sessions = state.store.list_agent_sessions().unwrap_or_default();
    let envs: Vec<Value> = sessions
        .into_iter()
        .map(|s| {
            json!({
                "id": s.sandbox_id,
                "agent_id": s.entity_id,
                "name": if s.name.is_empty() { s.entity_id.clone() } else { s.name },
                "tenant_id": tenant,
                "driver": "local",
                "allocation_mode": "shared_host",
                "status": s.status,
            })
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "tenant_id": tenant,
        "environments": envs,
    })))
}

/// `POST /infra/v1/update` — Embedded self-update endpoint on `metrodeck-daemon`.
/// Protected by `daemon_auth_middleware` (OIDC / pairing token / device session / loopback)
/// so headless `metrodeck-daemon` host nodes (e.g. Homelab) can self-update directly without
/// needing a separate `ae-infra` binary.
pub async fn infra_v1_update(
    State(state): State<AppState>,
    body: Option<Json<TriggerInfraUpdateRequest>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let result = crate::updater::trigger_self_update_for_infra_target(
        &state,
        req.auto_restart,
        req.dry_run,
        req.target_version.as_deref(),
        req.auto_triggered,
    )
    .await?;
    Ok(Json(result))
}

// -----------------------------------------------------------------------------
// Managed Infra Registry & 1-Click Installers (`/api/v1/infras/*`)
// -----------------------------------------------------------------------------

pub async fn api_list_infras(State(state): State<AppState>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut infras = state
        .store
        .list_managed_infras()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let local_cfg = get_local_infra_config(&state);
    let mut resolved_endpoints = serde_json::Map::new();
    for inf in &mut infras {
        if !is_self_machine_infra(&state, inf) {
            let (live_online, live_version) =
                crate::peer_federation::live_peer_cache_snapshot(&inf.id);
            if let Some(ver) = live_version {
                inf.version = Some(ver);
            }
            if let Some(online) = live_online {
                inf.health = if online {
                    HealthState::Healthy
                } else {
                    HealthState::Offline
                };
            }
        }
        if let Some(url) = get_resolved_infra_endpoint(&inf.id) {
            let kind = classify_endpoint_transport(&url);
            resolved_endpoints.insert(
                inf.id.clone(),
                json!({
                    "url": url,
                    "kind": kind,
                    "online": inf.health != HealthState::Offline,
                }),
            );
        }
    }
    Ok(Json(json!({
        "ok": true,
        "infras": infras,
        "local_infra": local_cfg,
        "resolved_endpoints": resolved_endpoints,
    })))
}

pub async fn api_delete_infra(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    delete_infra_token(&state, &id);
    clear_resolved_infra_endpoint(&id);
    if id == "local-pc" {
        let mut local_cfg = get_local_infra_config(&state);
        if local_cfg.enabled {
            local_cfg.enabled = false;
            let _ = state
                .store
                .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg);
        }
    }
    let seq = state
        .store
        .delete_managed_infra(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    // Remove stale exported JSON file from portable tree immediately so restore/sync won't re-import it.
    let safe_id: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let portable_file = crate::storage_sync::default_portable_dir(&state)
        .join("infras")
        .join(format!("{safe_id}.json"));
    let _ = std::fs::remove_file(portable_file);
    Ok(Json(json!({ "ok": true, "deleted_id": id, "seq": seq })))
}

static RESOLVED_INFRA_ENDPOINTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = std::sync::OnceLock::new();

fn resolved_infra_endpoints_map(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    RESOLVED_INFRA_ENDPOINTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn remember_resolved_infra_endpoint(infra_id: &str, url: &str) {
    let clean = url.trim().trim_end_matches('/').to_string();
    if clean.is_empty() {
        return;
    }
    let mut guard = resolved_infra_endpoints_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(infra_id.to_string(), clean);
}

pub(crate) fn get_resolved_infra_endpoint(infra_id: &str) -> Option<String> {
    let guard = resolved_infra_endpoints_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.get(infra_id).cloned()
}

pub(crate) fn classify_endpoint_transport(url: &str) -> &'static str {
    let a = crate::net_routes::assess_sync(url);
    if let Some(mesh) = a.mesh {
        return match mesh {
            crate::net_routes::MeshProduct::Tailscale => "tailscale",
            crate::net_routes::MeshProduct::Netbird => "netbird",
            crate::net_routes::MeshProduct::Zerotier | crate::net_routes::MeshProduct::Wireguard => {
                "tailscale"
            }
        };
    }
    match a.kind {
        crate::net_routes::RouteKind::Loopback => "localhost",
        crate::net_routes::RouteKind::Mesh => "tailscale",
        crate::net_routes::RouteKind::Lan => "lan",
        crate::net_routes::RouteKind::Https | crate::net_routes::RouteKind::Public => "public",
        crate::net_routes::RouteKind::Invalid => "lan",
    }
}

fn clear_resolved_infra_endpoint(infra_id: &str) {
    let mut guard = resolved_infra_endpoints_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.remove(infra_id);
}

fn is_loopback_http_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    bare == "localhost" || bare == "127.0.0.1" || bare == "::1" || bare == "0.0.0.0"
}

/// Build the prioritized, deduplicated list of reachable endpoint candidates for probing a
/// `ManagedInfraSpec` from THIS daemon without mutating the shared synced `spec.endpoint`.
///
/// Order:
/// 1. Cached last-working endpoint for this daemon process (if still present in `spec`).
/// 2. Primary `spec.endpoint` + `spec.endpoints` sorted by priority (virtual bridge IPs pruned).
/// 3. Fallback: unified Core Daemon endpoints from `metadata.daemon_endpoints` / `daemon_endpoint`
///    (since `ae-daemon` also serves `/infra/v1/info` and `/infra/v1/telemetry`).
pub(crate) fn collect_infra_probe_candidates(spec: &ManagedInfraSpec) -> Vec<String> {
    let mut scored: Vec<(u16, String)> = Vec::new();

    let primary = spec.endpoint.trim().trim_end_matches('/').to_string();
    let allow_loopback = is_loopback_http_url(&primary);
    let has_explicit_daemon_endpoints = spec
        .metadata
        .get("daemon_endpoints")
        .is_some_and(|s| !s.trim().is_empty())
        || spec
            .metadata
            .get("daemon_endpoint")
            .is_some_and(|s| !s.trim().is_empty());

    // When explicit unified Core Daemon endpoints (`:8420`) are configured, prefer them ahead of
    // legacy standalone `ae-infra` (`:8430`) endpoints so version probing doesn't ping-pong with
    // legacy `0.1.0` info payloads.
    if let Some(raw_list) = spec.metadata.get("daemon_endpoints") {
        for (idx, part) in raw_list.split([',', ';', '\n']).enumerate() {
            let u = part.trim().trim_end_matches('/').to_string();
            if u.is_empty() || (!allow_loopback && is_loopback_http_url(&u)) {
                continue;
            }
            scored.push((6u16.saturating_add(idx as u16), u));
        }
    }
    if let Some(raw_single) = spec.metadata.get("daemon_endpoint") {
        let u = raw_single.trim().trim_end_matches('/').to_string();
        if !u.is_empty() && (allow_loopback || !is_loopback_http_url(&u)) {
            scored.push((9, u));
        }
    }

    if !primary.is_empty() {
        scored.push((if has_explicit_daemon_endpoints { 25 } else { 5 }, primary));
    }

    for ep in &spec.endpoints {
        let u = ep.url.trim().trim_end_matches('/').to_string();
        if u.is_empty() || (!allow_loopback && is_loopback_http_url(&u)) {
            continue;
        }
        let base = if has_explicit_daemon_endpoints { 30u16 } else { 10u16 };
        scored.push((base.saturating_add(ep.priority as u16), u));
    }

    scored.sort_by_key(|(prio, _)| *prio);
    let mut seen = std::collections::HashSet::new();
    let deduped: Vec<String> = scored
        .into_iter()
        .filter(|(_, u)| seen.insert(u.clone()))
        .map(|(_, u)| u)
        .collect();

    let non_bridge: Vec<String> = deduped
        .iter()
        .filter(|u| !is_likely_virtual_bridge_url(u))
        .cloned()
        .collect();
    let mut out = if non_bridge.is_empty() {
        deduped
    } else {
        non_bridge
    };

    if let Some(cached) = get_resolved_infra_endpoint(&spec.id) {
        if let Some(pos) = out.iter().position(|u| u == &cached) {
            if pos > 0 {
                let item = out.remove(pos);
                out.insert(0, item);
            }
        }
    }

    out
}

async fn fetch_remote_infra_info_with_client(
    client: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
) -> Result<Value, String> {
    let base = endpoint.trim_end_matches('/');
    crate::extensions::validate_outbound_http_url(base, &[])?;
    let mut req = client.get(format!("{base}/infra/v1/info"));
    if let Some(t) = token {
        if !t.is_empty() {
            req = req.bearer_auth(t);
        }
    }
    let resp = req.send().await.map_err(|e| format!("probe failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    crate::peer_federation::read_bounded_json::<Value>(
        resp,
        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
    )
    .await
    .map_err(|e| format!("invalid info json: {e}"))
}

async fn fetch_remote_infra_info(endpoint: &str, token: Option<&str>) -> Result<Value, String> {
    let client =
        crate::net_security::build_lan_http_client(std::time::Duration::from_secs(6), false)?;
    fetch_remote_infra_info_with_client(&client, endpoint, token).await
}

async fn fetch_remote_infra_telemetry_with_client(
    client: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
) -> Result<Value, String> {
    let base = endpoint.trim_end_matches('/');
    crate::extensions::validate_outbound_http_url(base, &[])?;
    let mut req = client.get(format!("{base}/infra/v1/telemetry"));
    if let Some(t) = token {
        if !t.is_empty() {
            req = req.bearer_auth(t);
        }
    }
    let resp = req.send().await.map_err(|e| format!("telemetry failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    crate::peer_federation::read_bounded_json::<Value>(
        resp,
        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
    )
    .await
    .map_err(|e| format!("invalid telemetry json: {e}"))
}

fn extract_url_host_lower(raw: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase(),
    )
}

fn is_loopback_host_str(host_lower: &str) -> bool {
    if host_lower == "localhost" || host_lower.ends_with(".localhost") {
        return true;
    }
    host_lower.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    })
}

fn is_tailscale_or_netbird_host_str(host_lower: &str) -> bool {
    crate::net_routes::looks_like_mesh_host(host_lower)
}

fn is_private_lan_or_mesh_host_str(host_lower: &str) -> bool {
    if is_tailscale_or_netbird_host_str(host_lower) || host_lower.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = host_lower.parse::<std::net::IpAddr>() {
        return crate::net_security::is_private_or_loopback_ip(ip)
            && !crate::net_security::is_metadata_or_special_ip(ip);
    }
    false
}

/// Security (SRV-R6-H1 / NET-R7-C1): Filter endpoints advertised by an unauthenticated
/// `/infra/v1/info` probe so a hostile or compromised endpoint cannot inject metadata IPs,
/// loopback targets, or cross-origin public/HTTPS hosts (even `*.ts.net` / `*.netbird.*`),
/// and can never outrank operator-configured origins.
fn filter_safe_probed_endpoints(
    configured_endpoint: &str,
    existing_endpoints: &[InfraEndpointCandidate],
    discovered: Vec<InfraEndpointCandidate>,
) -> Vec<InfraEndpointCandidate> {
    let cfg_trimmed = configured_endpoint.trim().trim_end_matches('/');
    let Some(cfg_host) = extract_url_host_lower(cfg_trimmed) else {
        return Vec::new();
    };
    let cfg_is_loopback = is_loopback_host_str(&cfg_host);
    let cfg_is_private_or_mesh = is_private_lan_or_mesh_host_str(&cfg_host);
    let cfg_is_https = cfg_trimmed.to_ascii_lowercase().starts_with("https://");

    let mut allowed_hosts: std::collections::HashSet<String> = std::collections::HashSet::new();
    allowed_hosts.insert(cfg_host);
    for ep in existing_endpoints {
        if let Some(h) = extract_url_host_lower(&ep.url) {
            allowed_hosts.insert(h);
        }
    }

    // Operator-configured origins always retain priority over newly discovered cross-host IPs.
    let cross_host_priority_floor = existing_endpoints
        .iter()
        .map(|e| e.priority)
        .max()
        .unwrap_or(10)
        .saturating_add(10)
        .max(25);

    let mut out = Vec::new();
    for mut ep in discovered {
        let clean_url = ep.url.trim().trim_end_matches('/').to_string();
        if crate::extensions::validate_outbound_http_url(&clean_url, &[]).is_err() {
            continue;
        }
        let Some(cand_host) = extract_url_host_lower(&clean_url) else {
            continue;
        };
        if is_loopback_host_str(&cand_host) && !cfg_is_loopback {
            continue;
        }
        let cand_is_https = clean_url.to_ascii_lowercase().starts_with("https://");
        let same_known_host = allowed_hosts.contains(&cand_host);
        // Restrict cross-origin discovery strictly to non-HTTPS literal mesh IP addresses
        // (CGNAT 100.64.0.0/10 or Tailscale ULA fd7a:115c:a1e0::/48) when the configured origin
        // is itself a non-loopback private/mesh host (never arbitrary hostnames like `*.ts.net`
        // / `*.netbird.*`, never new cross-origin HTTPS, and never arbitrary RFC1918 LAN IPs
        // injected onto a loopback or different-host infra).
        let is_literal_mesh_ip = cand_host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| match ip {
                std::net::IpAddr::V4(v4) => {
                    crate::net_routes::in_cgnat(v4)
                        && !crate::net_security::is_metadata_or_special_v4(v4)
                }
                std::net::IpAddr::V6(v6) => crate::net_routes::in_tailscale_ula_v6(v6),
            });
        let allowed_cross_host_mesh_ip =
            !cfg_is_loopback && cfg_is_private_or_mesh && !cand_is_https && is_literal_mesh_ip;
        if !same_known_host && !allowed_cross_host_mesh_ip {
            continue;
        }
        // Prevent HTTPS -> non-mesh plaintext HTTP downgrade on cross-host discovery
        if cfg_is_https
            && !cand_is_https
            && !is_tailscale_or_netbird_host_str(&cand_host)
            && !cfg_is_loopback
        {
            continue;
        }
        if !same_known_host {
            ep.priority = ep.priority.max(cross_host_priority_floor);
        }
        ep.url = clean_url;
        out.push(ep);
    }
    out
}

/// Race all non-virtual candidate endpoints for `spec` in parallel with early-exit:
/// - For `InfraAuthMode::Oidc`, prefers an endpoint where OIDC bearer tokens may legally be sent
///   (HTTPS, loopback, or active Tailscale WireGuard tunnel) over plain-HTTP LAN, matching
///   `peer_federation::pick_peer_endpoint` so authenticated follow-ups (`/telemetry`, `/environments`)
///   succeed instead of being refused on plain LAN HTTP.
/// - Security (NET-R7-H3): Pre-validates every candidate URL with `validate_outbound_http_url`
///   and resolves a DNS-pinned OIDC client via `resolve_verified_infra_client_and_mode` per
///   candidate (zero DNS TOCTOU, never sends OIDC tokens over unverified/unpinned transport).
/// - If the best-ranked route responds first, returns immediately; otherwise waits a short 250ms
///   grace window for a higher-ranked route, then aborts any hanging LAN sockets.
/// - Records the winning URL in `RESOLVED_INFRA_ENDPOINTS` without mutating the synced `spec.endpoint`.
pub(crate) async fn probe_remote_infra_endpoints(
    spec: &ManagedInfraSpec,
    token: Option<&str>,
    timeout: std::time::Duration,
) -> Result<(String, Value), String> {
    let candidates: Vec<String> = collect_infra_probe_candidates(spec)
        .into_iter()
        .filter(|u| crate::extensions::validate_outbound_http_url(u, &[]).is_ok())
        .collect();
    if candidates.is_empty() {
        return Err("no valid endpoint candidates configured for infra".into());
    }
    let client = crate::net_security::build_lan_http_client(timeout, false)?;
    let needs_secure_oidc = effective_infra_auth_mode(spec) == InfraAuthMode::Oidc;
    if candidates.len() == 1 {
        let ep = candidates.into_iter().next().unwrap();
        let (eff_client, eff_tok) = if needs_secure_oidc && token.is_some() {
            match resolve_verified_infra_client_and_mode(spec, &ep, timeout).await {
                Ok((Some(pinned), true)) => (pinned, token),
                Ok((None, true)) => (client.clone(), token),
                _ => (client.clone(), None),
            }
        } else {
            (client.clone(), None)
        };
        let info = fetch_remote_infra_info_with_client(&eff_client, &ep, eff_tok).await?;
        remember_resolved_infra_endpoint(&spec.id, &ep);
        return Ok((ep, info));
    }

    let token_owned = token.map(String::from);
    let mut set = tokio::task::JoinSet::new();
    for (idx, url) in candidates.into_iter().enumerate() {
        let c = client.clone();
        let tok = token_owned.clone();
        let spec_clone = spec.clone();
        set.spawn(async move {
            let (eff_client, secure, eff_tok) = if needs_secure_oidc {
                if tok.is_some() {
                    match resolve_verified_infra_client_and_mode(&spec_clone, &url, timeout).await {
                        Ok((Some(pinned), true)) => (pinned, true, tok.as_deref()),
                        Ok((None, true)) => (c, true, tok.as_deref()),
                        _ => (c, false, None),
                    }
                } else {
                    // Public unauthenticated `/infra/v1/info` discovery: check transport safety
                    // quietly so plaintext LAN candidates don't spam OIDC bearer-token warnings
                    // every 30 seconds while still ranking verified mesh/HTTPS routes first.
                    let secure =
                        crate::peer_federation::is_secure_oidc_peer_transport(&url).await;
                    (c, secure, None)
                }
            } else {
                (c, true, tok.as_deref())
            };
            let res = fetch_remote_infra_info_with_client(&eff_client, &url, eff_tok).await;
            (idx, secure, url, res)
        });
    }

    let mut best_winner: Option<(bool, usize, String, Value)> = None;
    let mut last_err = String::from("all endpoint candidates unreachable");
    let mut grace_deadline: Option<tokio::time::Instant> = None;

    loop {
        if set.is_empty() {
            break;
        }
        let next_res = if let Some(deadline) = grace_deadline {
            tokio::select! {
                res = set.join_next() => res,
                _ = tokio::time::sleep_until(deadline) => break,
            }
        } else {
            set.join_next().await
        };

        let Some(joined) = next_res else {
            break;
        };
        match joined {
            Ok((idx, secure, url, Ok(info))) => {
                let rank = (needs_secure_oidc && !secure, idx);
                let is_better = best_winner
                    .as_ref()
                    .map_or(true, |(best_insecure, best_idx, _, _)| {
                        rank < (*best_insecure, *best_idx)
                    });
                if is_better {
                    best_winner = Some((rank.0, idx, url, info));
                }
                // Win immediately only when the top-priority candidate responded AND satisfies
                // OIDC transport security. When only an insecure LAN candidate has answered so far
                // for an OIDC peer, do NOT cut off slower secure Tailscale/HTTPS candidates at
                // 250ms — wait for a secure candidate (or the outer probe timeout) so a fast LAN
                // `/health` reply never poisons RESOLVED_INFRA_ENDPOINTS for 45s.
                if idx == 0 && !rank.0 {
                    break;
                }
                if !rank.0 && grace_deadline.is_none() {
                    grace_deadline =
                        Some(tokio::time::Instant::now() + std::time::Duration::from_millis(250));
                }
            }
            Ok((_, _, url, Err(err))) => {
                last_err = format!("{url}: {err}");
            }
            Err(join_err) => {
                last_err = format!("probe task failed: {join_err}");
            }
        }
    }

    // Dropping `set` aborts any still-pending hanging LAN/SYN probe tasks immediately.
    drop(set);

    if let Some((_, _, url, info)) = best_winner {
        remember_resolved_infra_endpoint(&spec.id, &url);
        Ok((url, info))
    } else {
        Err(last_err)
    }
}

/// Resolve the best currently reachable base URL for `spec` on THIS daemon (preferring the
/// per-daemon cached winner, or racing all filtered endpoints when not yet cached).
pub(crate) async fn resolve_active_infra_base_url(
    _state: &AppState,
    spec: &ManagedInfraSpec,
) -> String {
    let candidates = collect_infra_probe_candidates(spec);
    if let Some(cached) = get_resolved_infra_endpoint(&spec.id) {
        if candidates.iter().any(|c| c == &cached) {
            let needs_upgrade = effective_infra_auth_mode(spec) == InfraAuthMode::Oidc
                && !crate::peer_federation::is_secure_oidc_peer_transport(&cached).await
                && candidates.len() > 1;
            if !needs_upgrade {
                return cached;
            }
        }
    }
    if candidates.len() > 1 {
        if let Ok((winning, _)) =
            probe_remote_infra_endpoints(spec, None, std::time::Duration::from_millis(2500)).await
        {
            return winning;
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| spec.endpoint.trim_end_matches('/').to_string())
}

/// `POST /api/v1/infras/connect` — Connect an existing `ae-infra` node or control plane.
pub async fn api_connect_infra(
    State(state): State<AppState>,
    Json(req): Json<ConnectInfraRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let endpoint = req.endpoint.trim().trim_end_matches('/').to_string();
    if endpoint.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "endpoint URL is required" })),
        ));
    }
    // Security (SRV-R6-H1): Reject invalid/SSRF endpoint URLs up front instead of persisting
    // them in the offline fallback arm.
    crate::extensions::validate_outbound_http_url(&endpoint, &[]).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("invalid endpoint URL: {e}") })),
        )
    })?;
    for ep in &req.endpoints {
        let u = ep.url.trim();
        if u.is_empty() {
            continue;
        }
        crate::extensions::validate_outbound_http_url(u, &[]).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("invalid candidate endpoint URL '{u}': {e}") })),
            )
        })?;
    }

    let has_creds = req
        .auth_token
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    let probed = fetch_remote_infra_info(&endpoint, req.auth_token.as_deref()).await;
    let now = Utc::now();
    let explicit_oidc_requested =
        req.use_account_oidc || req.auth_mode == Some(InfraAuthMode::Oidc);

    let (
        mode,
        auth_mode,
        drivers,
        version,
        health,
        last_seen_at,
        discovered_endpoints,
        probe_detail,
        probed_machine_id,
        probed_name,
    ) = match probed {
        Ok(info) => {
            // A machine explicitly registered via `/api/v1/infras/connect` is a remote/peer
            // target — never misclassify it as *this* machine's `LocalHosted` record even if
            // the peer advertises `local_hosted` in its `/infra/v1/info`.
            let discovered_mode = info
                .get("mode")
                .or_else(|| info.get("kind"))
                .and_then(|v| serde_json::from_value::<ManagedInfraMode>(v.clone()).ok())
                .filter(|m| *m != ManagedInfraMode::LocalHosted)
                .or(req.mode)
                .unwrap_or(ManagedInfraMode::HostNode);
            // Security (SRV-R6-H1): NEVER allow unauthenticated `/infra/v1/info` to automatically
            // upgrade `auth_mode` to `InfraAuthMode::Oidc` unless explicitly requested by the operator,
            // and NEVER allow a legacy headless daemon's default `disabled` `/infra/v1/info` to
            // downgrade an explicitly requested OIDC or PairingToken configuration.
            let discovered_auth = match info
                .get("auth_mode")
                .and_then(|v| serde_json::from_value::<InfraAuthMode>(v.clone()).ok())
            {
                Some(InfraAuthMode::Oidc) if !explicit_oidc_requested => {
                    req.auth_mode.unwrap_or(if has_creds {
                        InfraAuthMode::PairingToken
                    } else {
                        InfraAuthMode::Disabled
                    })
                }
                Some(InfraAuthMode::Disabled) if explicit_oidc_requested => InfraAuthMode::Oidc,
                Some(InfraAuthMode::Disabled)
                    if req.auth_mode == Some(InfraAuthMode::PairingToken) || has_creds =>
                {
                    InfraAuthMode::PairingToken
                }
                Some(other) => other,
                None => req.auth_mode.unwrap_or(if explicit_oidc_requested {
                    InfraAuthMode::Oidc
                } else if has_creds {
                    InfraAuthMode::PairingToken
                } else {
                    InfraAuthMode::Disabled
                }),
            };
            let drivers: Vec<String> = info
                .get("drivers")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_else(|| vec!["local".into()]);
            let version = extract_probed_version(&info);
            let raw_eps: Vec<InfraEndpointCandidate> = info
                .get("endpoints")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let eps = prune_virtual_bridge_candidates(filter_safe_probed_endpoints(
                &endpoint,
                &req.endpoints,
                raw_eps,
            ));
            let machine_id = info
                .get("machine_infra_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 128
                        && *s != "local-pc"
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                })
                .map(String::from);
            let node_name = info
                .get("node_name")
                .or_else(|| info.get("name"))
                .or_else(|| info.get("hostname"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_raw_ip_or_url_name(s))
                .map(String::from);
            (
                discovered_mode,
                discovered_auth,
                drivers,
                version,
                HealthState::Healthy,
                Some(now),
                eps,
                "Connected and verified /infra/v1/info".to_string(),
                machine_id,
                node_name,
            )
        }
        Err(err_msg) => (
            req.mode.unwrap_or(ManagedInfraMode::HostNode),
            req.auth_mode.unwrap_or(if req.use_account_oidc {
                InfraAuthMode::Oidc
            } else if has_creds {
                InfraAuthMode::PairingToken
            } else {
                InfraAuthMode::Disabled
            }),
            vec![],
            None,
            HealthState::Offline,
            None,
            Vec::new(),
            format!("Saved Infra (offline during initial probe: {err_msg})"),
            None,
            None,
        ),
    };

    let mut endpoints = if !discovered_endpoints.is_empty() {
        discovered_endpoints
    } else {
        req.endpoints.clone()
    };
    if !endpoints.iter().any(|e| e.url.trim_end_matches('/') == endpoint) {
        let kind = if endpoint.contains(".netbird.")
            || (req.connectivity == Some(InfraConnectivityMode::Netbird)
                && endpoint.contains("://100."))
        {
            InfraEndpointKind::Netbird
        } else {
            endpoint_kind_from_url(&endpoint)
        };
        endpoints.push(InfraEndpointCandidate {
            kind,
            url: endpoint.clone(),
            priority: 15,
        });
    }
    endpoints.sort_by_key(|e| e.priority);

    // Match an existing physical machine record by canonical `machine_infra_id` or shared
    // non-virtual host IP/hostname so connecting via a LAN or Tailscale IP updates that single
    // machine's route list instead of minting a duplicate `infra-*` row!
    let mut incoming_hosts = std::collections::HashSet::new();
    if let Some(h) = extract_non_loopback_host(&endpoint) {
        incoming_hosts.insert(h);
    }
    for ep in &endpoints {
        if let Some(h) = extract_non_loopback_host(&ep.url) {
            incoming_hosts.insert(h);
        }
    }
    let existing_match = state
        .store
        .list_managed_infras()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.id != "local-pc" && m.mode != ManagedInfraMode::LocalHosted)
        .find(|m| {
            if let Some(ref mid) = probed_machine_id {
                if m.id == *mid || m.metadata.get("machine_infra_id") == Some(mid) {
                    return true;
                }
            }
            collect_comparable_hosts_for_infra(m)
                .iter()
                .any(|h| incoming_hosts.contains(h))
        });

    let requested_name = req.name.trim();
    let resolved_name = if let Some(ref existing) = existing_match {
        if !is_raw_ip_or_url_name(&existing.name) && is_raw_ip_or_url_name(requested_name) {
            existing.name.clone()
        } else if !is_raw_ip_or_url_name(requested_name) {
            requested_name.to_string()
        } else if let Some(ref pn) = probed_name {
            pn.clone()
        } else {
            existing.name.clone()
        }
    } else if !is_raw_ip_or_url_name(requested_name) {
        requested_name.to_string()
    } else if let Some(ref pn) = probed_name {
        pn.clone()
    } else {
        infer_friendly_machine_name(requested_name, &Default::default(), &endpoint, &endpoints)
    };

    let id = existing_match
        .as_ref()
        .map(|m| m.id.clone())
        .or_else(|| probed_machine_id.clone())
        .unwrap_or_else(|| metrodeck_protocol::unique_id(&resolved_name, "infra"));

    if let Some(tok) = req.auth_token.as_deref().filter(|s| !s.trim().is_empty()) {
        save_infra_token(&state, &id, tok)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))))?;
    }

    if let Some(ref existing) = existing_match {
        endpoints = merge_endpoint_candidate_lists(vec![existing.endpoints.clone(), endpoints]);
    }

    let resolved_oidc = if req.use_account_oidc || auth_mode == InfraAuthMode::Oidc {
        req.oidc.or_else(|| resolve_account_oidc_settings(&state))
    } else {
        req.oidc
    };

    let mut metadata = existing_match
        .as_ref()
        .map(|m| m.metadata.clone())
        .unwrap_or_default();
    if let Some(ref mid) = probed_machine_id {
        metadata.insert("machine_infra_id".into(), mid.clone());
    }
    if let Some(ref pn) = probed_name {
        metadata.insert("node_name".into(), pn.clone());
    }
    let mut tags = existing_match
        .as_ref()
        .map(|m| m.tags.clone())
        .unwrap_or_default();
    for t in req.tags {
        if !tags.contains(&t) {
            tags.push(t);
        }
    }

    let spec = ManagedInfraSpec {
        id: id.clone(),
        name: resolved_name,
        mode,
        endpoint,
        endpoints,
        connectivity: req.connectivity.unwrap_or_default(),
        auth_mode: if req.use_account_oidc {
            InfraAuthMode::Oidc
        } else {
            auth_mode
        },
        oidc: resolved_oidc,
        allocation_mode: req.allocation_mode.unwrap_or_default(),
        drivers,
        has_credentials: has_creds || existing_match.as_ref().map(|m| m.has_credentials).unwrap_or(false),
        health,
        version,
        last_seen_at,
        setup_state: Some(if health == HealthState::Healthy {
            InfraSetupState::Ready
        } else {
            InfraSetupState::Failed
        }),
        setup_error: if health == HealthState::Healthy {
            None
        } else {
            Some(probe_detail.clone())
        },
        setup_steps: Vec::new(),
        last_setup_at: Some(now),
        strict_mode: existing_match.as_ref().map(|m| m.strict_mode).unwrap_or(false),
        ssh_target: existing_match.as_ref().and_then(|m| m.ssh_target.clone()),
        ssh_port: existing_match.as_ref().and_then(|m| m.ssh_port),
        ssh_secret_id: existing_match.as_ref().and_then(|m| m.ssh_secret_id.clone()),
        compute_policy: existing_match
            .as_ref()
            .map(|m| m.compute_policy.clone())
            .unwrap_or_default(),
        tags,
        metadata,
        created_at: existing_match.as_ref().map(|m| m.created_at).unwrap_or(now),
        updated_at: now,
    };

    let (saved, seq) = state
        .store
        .upsert_managed_infra(spec)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let _ = consolidate_duplicate_managed_infras(&state);
    crate::storage_sync::mark_storage_dirty("infra_connect");

    Ok(Json(json!({
        "ok": true,
        "infra": saved,
        "probe_detail": probe_detail,
        "seq": seq,
    })))
}

/// `POST /api/v1/infras/{id}/probe` — Refresh health, info, and live telemetry from an Infra.
/// Races all configured endpoints (LAN, Tailscale, NetBird, Public) in parallel so clients on
/// different networks (e.g. Desktop on LAN + MacBook on Tailscale) each reach the machine via
/// their own working route without overwriting each other's synced `spec.endpoint`.
pub async fn api_probe_infra(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut spec = state
        .store
        .get_managed_infra(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let info_res = probe_remote_infra_endpoints(
        &spec,
        None,
        std::time::Duration::from_secs(4),
    )
    .await;

    let mut probed_endpoint: Option<String> = None;
    let mut probe_error: Option<String> = None;
    // Short-circuit offline probes: skip telemetry round-trip when info probe already failed!
    let mut telem_res = if let Ok((ref active_ep, _)) = info_res {
        probed_endpoint = Some(active_ep.clone());
        match resolve_verified_infra_client_and_mode(
            &spec,
            active_ep,
            std::time::Duration::from_secs(4),
        )
        .await
        {
            Ok((pinned_client, transport_verified)) => {
                let fallback_client = if pinned_client.is_none() {
                    crate::net_security::build_lan_http_client(
                        std::time::Duration::from_secs(4),
                        false,
                    )
                } else {
                    // Unused when `pinned_client` is `Some`.
                    Err("unused".into())
                };
                let client_res = match pinned_client.as_ref() {
                    Some(c) => Ok(c),
                    None => fallback_client.as_ref().map_err(|e| e.clone()),
                };
                match client_res {
                    Ok(effective_client) => {
                        let token = resolve_infra_auth_token_with_verified_transport(
                            &state,
                            &spec,
                            false,
                            transport_verified,
                        )
                        .await;
                        let mut res = fetch_remote_infra_telemetry_with_client(
                            effective_client,
                            active_ep,
                            token.as_deref(),
                        )
                        .await;
                        if res.is_err() && effective_infra_auth_mode(&spec) == InfraAuthMode::Oidc {
                            if let Ok(Some(fresh_tok)) = tokio::time::timeout(
                                std::time::Duration::from_secs(5),
                                resolve_infra_auth_token_with_verified_transport(
                                    &state,
                                    &spec,
                                    true,
                                    transport_verified,
                                ),
                            )
                            .await
                            {
                                res = fetch_remote_infra_telemetry_with_client(
                                    effective_client,
                                    active_ep,
                                    Some(fresh_tok.as_str()),
                                )
                                .await;
                            }
                        }
                        res
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    } else {
        Err("infra offline".into())
    };
    let _ = &mut telem_res;

    let was_offline = spec.health == HealthState::Offline;
    let prev_version = spec.version.clone();
    let prev_update_state = spec.metadata.get("update_state").cloned();
    let now = Utc::now();
    // Read the updating signal from the auth-guarded `/infra/v1/telemetry` response first;
    // only fall back to `/infra/v1/info` for older pre-v0.3.19 peer daemons.
    let auth_telem_ok = telem_res.is_ok();
    let auth_telem_update = telem_res.as_ref().ok().and_then(|t| {
        t.get("update_state")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| crate::updater::is_active_update_state(Some(s)))
            .map(|state_str| {
                let msg = t
                    .get("update_message")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let target_ver = t
                    .get("update_target_version")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let started_at = t
                    .get("update_started_at")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                (state_str.to_string(), msg, target_ver, started_at)
            })
    });
    match info_res {
        Ok((_active_ep, info)) => {
            spec.health = HealthState::Healthy;
            spec.last_seen_at = Some(now);
            if let Some(v) = extract_probed_version(&info) {
                spec.version = Some(v);
            }
            let version_changed = prev_version.is_some() && spec.version != prev_version;
            let legacy_info_update = info
                .get("update_state")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| crate::updater::is_active_update_state(Some(s)))
                .map(String::from);
            if let Some((upd_state, upd_msg, upd_target, upd_started)) = auth_telem_update {
                spec.metadata.insert("update_state".into(), upd_state);
                spec.metadata.insert(
                    "update_started_at".into(),
                    upd_started.unwrap_or_else(|| now.to_rfc3339()),
                );
                if let Some(m) = upd_msg {
                    spec.metadata.insert("update_message".into(), m);
                } else {
                    spec.metadata.remove("update_message");
                }
                if let Some(tv) = upd_target {
                    spec.metadata.insert("update_target_version".into(), tv);
                } else {
                    spec.metadata.remove("update_target_version");
                }
            } else if let Some(upd_state) = legacy_info_update {
                spec.metadata.insert("update_state".into(), upd_state);
                spec.metadata
                    .insert("update_started_at".into(), now.to_rfc3339());
            } else if crate::updater::is_active_update_state(
                spec.metadata.get("update_state").map(String::as_str),
            ) {
                let elapsed_secs = spec
                    .metadata
                    .get("update_started_at")
                    .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds())
                    .unwrap_or(999);
                let should_clear = version_changed
                    || was_offline
                    || (auth_telem_ok && elapsed_secs >= 20)
                    || elapsed_secs >= 180;
                if should_clear {
                    spec.metadata.remove("update_state");
                    spec.metadata.remove("update_started_at");
                    spec.metadata.remove("update_message");
                    spec.metadata.remove("update_target_version");
                }
            }
            if let Some(d) = info.get("drivers").and_then(|x| serde_json::from_value::<Vec<String>>(x.clone()).ok()) {
                spec.drivers = d;
            }
            let existing_eff_auth = effective_infra_auth_mode(&spec);
            if existing_eff_auth != spec.auth_mode {
                spec.auth_mode = existing_eff_auth;
            }
            if let Some(m) = info
                .get("auth_mode")
                .and_then(|x| serde_json::from_value::<InfraAuthMode>(x.clone()).ok())
            {
                // Security (SRV-R6-H1): NEVER allow unauthenticated `/infra/v1/info` to
                // automatically upgrade `auth_mode` to `InfraAuthMode::Oidc`, and NEVER let a
                // legacy headless daemon's default `local_infra.auth_mode = disabled` downgrade
                // an explicitly configured OIDC or PairingToken machine.
                let is_unsafe_upgrade =
                    m == InfraAuthMode::Oidc && spec.auth_mode != InfraAuthMode::Oidc;
                let is_downgrade_to_disabled =
                    m == InfraAuthMode::Disabled && spec.auth_mode != InfraAuthMode::Disabled;
                if !is_unsafe_upgrade && !is_downgrade_to_disabled {
                    spec.auth_mode = m;
                }
            }
            if let Some(raw_eps) = info.get("endpoints").and_then(|x| serde_json::from_value::<Vec<InfraEndpointCandidate>>(x.clone()).ok()) {
                let mut filtered = prune_virtual_bridge_candidates(filter_safe_probed_endpoints(
                    &spec.endpoint,
                    &spec.endpoints,
                    raw_eps,
                ));
                if !filtered.is_empty() {
                    let configured_norm = spec.endpoint.trim().trim_end_matches('/');
                    if !filtered
                        .iter()
                        .any(|e| e.url.trim().trim_end_matches('/') == configured_norm)
                    {
                        if let Some(existing_primary) = spec
                            .endpoints
                            .iter()
                            .find(|e| e.url.trim().trim_end_matches('/') == configured_norm)
                            .cloned()
                        {
                            filtered.push(existing_primary);
                        } else if !configured_norm.is_empty() {
                            filtered.push(InfraEndpointCandidate {
                                kind: if configured_norm.starts_with("https://") {
                                    InfraEndpointKind::Public
                                } else {
                                    InfraEndpointKind::Lan
                                },
                                url: configured_norm.to_string(),
                                priority: 15,
                            });
                        }
                    }
                    // Preserve any existing non-bridge mesh/public routes that an older ae-infra didn't advertise.
                    for existing in &spec.endpoints {
                        if is_likely_virtual_bridge_url(&existing.url) {
                            continue;
                        }
                        if matches!(
                            existing.kind,
                            InfraEndpointKind::Tailscale
                                | InfraEndpointKind::Netbird
                                | InfraEndpointKind::Public
                        ) && !filtered
                            .iter()
                            .any(|e| e.url.trim_end_matches('/') == existing.url.trim_end_matches('/'))
                        {
                            filtered.push(existing.clone());
                        }
                    }
                    filtered.sort_by_key(|e| e.priority);
                    spec.endpoints = filtered;
                }
            }
            if let Some(au) = info.get("auto_update_enabled").and_then(|x| x.as_bool()) {
                spec.metadata.insert("auto_update_enabled".into(), au.to_string());
            }
            if let Some(cp) = info.get("allow_client_ping_update").and_then(|x| x.as_bool()) {
                spec.metadata.insert("allow_client_ping_update".into(), cp.to_string());
            }
            if let Some(provs) = info.get("auth_providers").and_then(|x| x.as_array()) {
                let list: Vec<&str> = provs.iter().filter_map(|p| p.as_str()).collect();
                if !list.is_empty() {
                    spec.metadata.insert("auth_providers".into(), list.join(","));
                }
            }
        }
        Err(err) => {
            spec.health = HealthState::Offline;
            if crate::updater::is_active_update_state(
                spec.metadata.get("update_state").map(String::as_str),
            ) {
                let elapsed_secs = spec
                    .metadata
                    .get("update_started_at")
                    .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds())
                    .unwrap_or(999);
                if elapsed_secs >= 180 {
                    spec.metadata.remove("update_state");
                    spec.metadata.remove("update_started_at");
                    spec.metadata.remove("update_message");
                    spec.metadata.remove("update_target_version");
                } else {
                    spec.metadata
                        .insert("update_state".into(), "restarting".into());
                }
            }
            probe_error = Some(err);
        }
    }

    let became_healthy = was_offline && spec.health == HealthState::Healthy;
    let health_changed = (was_offline && spec.health != HealthState::Offline)
        || (!was_offline && spec.health == HealthState::Offline);
    let update_state_changed =
        prev_update_state.as_deref() != spec.metadata.get("update_state").map(String::as_str);

    let telemetry = telem_res.ok();
    // Guard against race where the user deleted this Infra while the HTTP probe was in flight!
    let Some((saved, seq)) = state
        .store
        .update_managed_infra_if_exists(spec.clone())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?
    else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{}' was deleted", id) })),
        ));
    };

    if let Some(ref t) = telemetry {
        let compute: Option<ComputeTelemetry> = t
            .get("compute")
            .and_then(|c| serde_json::from_value(c.clone()).ok());
        if let Some(ref c) = compute {
            state
                .compute
                .record_telemetry_sample(&saved.id, c, Utc::now());
        }
        let ups = t
            .get("ups")
            .and_then(|u| serde_json::from_value(u.clone()).ok());
        let kind = match saved.mode {
            ManagedInfraMode::ControlPlane => InfraKind::ProxmoxNode,
            ManagedInfraMode::LocalHosted | ManagedInfraMode::HostNode => InfraKind::HomelabHost,
        };
        let _ = state.store.ingest_infra(InfraTelemetryIngest {
            node_id: saved.id.clone(),
            name: saved.name.clone(),
            kind,
            health: Some(saved.health),
            compute,
            ups,
            labels: saved.metadata.clone(),
            extra: t.clone(),
        });
    }

    if health_changed {
        let _ = state.store.append_event(
            "infra.health_changed",
            Some(saved.id.clone()),
            None,
            json!({
                "infra_id": saved.id,
                "name": saved.name,
                "health": saved.health,
                "version": saved.version,
                "update_state": saved.metadata.get("update_state"),
                "update_message": saved.metadata.get("update_message"),
                "update_started_at": saved.metadata.get("update_started_at"),
            }),
        );
    }
    if update_state_changed {
        let cur_upd = saved.metadata.get("update_state").map(String::as_str);
        let _ = state.store.append_event(
            "infra.update_state_changed",
            Some(saved.id.clone()),
            None,
            json!({
                "infra_id": saved.id,
                "name": saved.name,
                "health": saved.health,
                "version": saved.version,
                "updating": crate::updater::is_active_update_state(cur_upd),
                "update_state": cur_upd,
                "update_message": saved.metadata.get("update_message"),
                "update_target_version": saved.metadata.get("update_target_version"),
                "update_started_at": saved.metadata.get("update_started_at"),
            }),
        );
    }
    let drained_prompts = if became_healthy {
        crate::engine::drain_prompts_waiting_for_infra(&state, &saved.id).await
    } else {
        0
    };

    let fleet_target = crate::updater::effective_fleet_target_version();
    let update_recommended = saved
        .version
        .as_deref()
        .and_then(|iv| {
            let infra_sv = crate::updater::SemVer::parse(iv)?;
            let target_sv = fleet_target
                .clone()
                .or_else(|| crate::updater::SemVer::parse(crate::updater::DAEMON_VERSION))?;
            Some(target_sv > infra_sv)
        })
        .unwrap_or(false);

    let reachable = saved.health != HealthState::Offline;
    if reachable && update_recommended {
        maybe_schedule_peer_fleet_auto_update(&state, &saved, saved.version.as_deref());
    }
    Ok(Json(json!({
        "ok": reachable,
        "infra": saved,
        "probed_endpoint": probed_endpoint,
        "probe_error": probe_error,
        "telemetry": telemetry,
        "drained_prompts": drained_prompts,
        "daemon_version": crate::updater::DAEMON_VERSION,
        "fleet_target_version": fleet_target.map(|v| v.to_string()),
        "update_recommended": update_recommended,
        "seq": seq,
    })))
}

/// Effective authentication mode for a remote `ManagedInfraSpec`:
/// - Respects explicit `metadata.daemon_auth_mode` (`oidc` / `pairing_token`), matching
///   `peer_federation.rs` and `InfraMonitorView.vue`.
/// - Auto-heals specs that carry explicit operator `spec.oidc = Some(...)` config but were
///   previously downgraded to `Disabled` by an older headless daemon's `/infra/v1/info`.
/// - Never upgrades an unconfigured `Disabled` spec to `Oidc` (preserves SRV-R6-H1).
pub(crate) fn effective_infra_auth_mode(infra: &ManagedInfraSpec) -> InfraAuthMode {
    if let Some(raw) = infra.metadata.get("daemon_auth_mode") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "oidc" | "google" | "jwt" => return InfraAuthMode::Oidc,
            "pairing_token" | "pairing" | "token" => return InfraAuthMode::PairingToken,
            _ => {}
        }
    }
    if infra.auth_mode == InfraAuthMode::Disabled && infra.oidc.is_some() {
        return InfraAuthMode::Oidc;
    }
    infra.auth_mode
}

/// Resolve bearer token for a remote `ManagedInfraSpec`:
/// - When effective auth mode is `Oidc`: ALWAYS prefer the user's live vaulted OIDC `id_token` from
///   Setup Account Sign-In so an older saved per-Infra token file (e.g. an expired JWT from
///   initial pairing) never shadows fresh OIDC credentials; fall back to `load_infra_token`
///   only when no OIDC account token is present.
/// - Otherwise (`PairingToken` / static bearer): load the vaulted per-Infra token.
pub fn resolve_infra_auth_token_for_endpoint(
    state: &AppState,
    infra: &ManagedInfraSpec,
    target_endpoint: &str,
) -> Option<String> {
    if effective_infra_auth_mode(infra) == InfraAuthMode::Oidc {
        // Security (SRV-R6-H1): Never return an OIDC bearer token for an insecure plaintext
        // public/LAN `http://` endpoint (only HTTPS, loopback, or active Tailscale tunnel).
        if !crate::peer_federation::is_secure_oidc_peer_url_sync(target_endpoint) {
            tracing::warn!(
                infra_id = %infra.id,
                endpoint = %target_endpoint,
                "Refusing to attach OIDC bearer token over insecure HTTP infra endpoint"
            );
            return None;
        }
        let vaulted = crate::account_sync::load_oidc_id_token(state);
        if let Some(ref oidc) = vaulted {
            if !crate::auth::jwt_is_expired(oidc) {
                return Some(oidc.clone());
            }
        }
        if let Some(live) = crate::auth::latest_verified_oidc_jwt(
            infra.oidc.as_ref().map(|o| o.issuer_url.as_str()),
        ) {
            return Some(live);
        }
        if let Some(oidc) = vaulted {
            return Some(oidc);
        }
        return load_infra_token(state, &infra.id);
    }
    load_infra_token(state, &infra.id)
}

pub fn resolve_infra_auth_token(state: &AppState, infra: &ManagedInfraSpec) -> Option<String> {
    let active = get_resolved_infra_endpoint(&infra.id);
    let target = active.as_deref().unwrap_or(&infra.endpoint);
    resolve_infra_auth_token_for_endpoint(state, infra, target)
}

/// Resolve OIDC transport ONCE for `target_url` and construct a DNS-pinned client when
/// `PinnedMesh` is used. For `InfraAuthMode::Oidc`, FAILS CLOSED (`Err`) if transport
/// verification or pinned client construction fails (zero TOCTOU / zero unpinned fallback).
async fn resolve_verified_infra_client_and_mode(
    spec: &ManagedInfraSpec,
    target_url: &str,
    timeout: std::time::Duration,
) -> Result<(Option<reqwest::Client>, bool), String> {
    if effective_infra_auth_mode(spec) != InfraAuthMode::Oidc {
        return Ok((None, false));
    }
    let Some(tr) = crate::peer_federation::resolve_secure_oidc_peer_transport(target_url).await
    else {
        tracing::warn!(
            infra_id = %spec.id,
            endpoint = %target_url,
            "Refusing to attach OIDC bearer token over insecure/unverified infra endpoint"
        );
        return Err(format!(
            "refusing OIDC request to '{}' over insecure/unverified transport",
            spec.name
        ));
    };
    match &tr {
        crate::peer_federation::ValidatedOidcTransport::HttpsOrLoopback => Ok((None, true)),
        crate::peer_federation::ValidatedOidcTransport::PinnedMesh { .. } => {
            let Some(built) = crate::peer_federation::build_pinned_oidc_client(&tr, timeout) else {
                return Err(format!(
                    "failed to build pinned mesh HTTP client for infra '{}'",
                    spec.name
                ));
            };
            Ok((Some(built), true))
        }
    }
}

async fn resolve_infra_auth_token_with_verified_transport(
    state: &AppState,
    infra: &ManagedInfraSpec,
    force_refresh: bool,
    transport_verified: bool,
) -> Option<String> {
    if effective_infra_auth_mode(infra) == InfraAuthMode::Oidc {
        if !transport_verified {
            return None;
        }
        // Fast path: when not forcing a refresh, return an already-valid vaulted OIDC id_token or
        // live verified client JWT immediately without blocking on a Google OAuth network round-trip.
        if !force_refresh {
            if let Some(oidc) = crate::account_sync::load_oidc_id_token(state) {
                if !crate::auth::jwt_is_expired(&oidc) {
                    return Some(oidc);
                }
            }
            if let Some(live) = crate::auth::latest_verified_oidc_jwt(
                infra.oidc.as_ref().map(|o| o.issuer_url.as_str()),
            ) {
                return Some(live);
            }
        }
        // Proactively refresh expired/missing OIDC tokens, or force-refresh immediately on 401 retry.
        let _ = crate::account_sync::load_fresh_google_drive_token(state, force_refresh).await;
        let vaulted = crate::account_sync::load_oidc_id_token(state);
        if let Some(ref oidc) = vaulted {
            if !crate::auth::jwt_is_expired(oidc) {
                return Some(oidc.clone());
            }
        }
        // If the daemon's own vaulted OIDC token is missing or still expired (e.g. invalidated
        // broker refresh token), fall back to the latest live verified OIDC JWT from an active client.
        if let Some(live) = crate::auth::latest_verified_oidc_jwt(
            infra.oidc.as_ref().map(|o| o.issuer_url.as_str()),
        ) {
            return Some(live);
        }
        if let Some(oidc) = vaulted {
            return Some(oidc);
        }
        return load_infra_token(state, &infra.id);
    }
    load_infra_token(state, &infra.id)
}

pub(crate) async fn resolve_infra_auth_token_fresh_for_endpoint(
    state: &AppState,
    infra: &ManagedInfraSpec,
    target_endpoint: &str,
    force_refresh: bool,
) -> Option<String> {
    let transport_verified = if effective_infra_auth_mode(infra) == InfraAuthMode::Oidc {
        let ok = crate::peer_federation::is_secure_oidc_peer_transport(target_endpoint).await;
        if !ok {
            tracing::warn!(
                infra_id = %infra.id,
                endpoint = %target_endpoint,
                "Refusing to attach OIDC bearer token over insecure HTTP infra endpoint"
            );
        }
        ok
    } else {
        false
    };
    resolve_infra_auth_token_with_verified_transport(
        state,
        infra,
        force_refresh,
        transport_verified,
    )
    .await
}

pub(crate) async fn resolve_infra_auth_token_fresh(
    state: &AppState,
    infra: &ManagedInfraSpec,
    force_refresh: bool,
) -> Option<String> {
    let active = get_resolved_infra_endpoint(&infra.id);
    let target = active.as_deref().unwrap_or(&infra.endpoint);
    resolve_infra_auth_token_fresh_for_endpoint(state, infra, target, force_refresh).await
}

/// `GET /api/v1/infras/{id}/environments` — List live VMs / compute environments on a Managed Infra
/// so operators can land a new agent session into an existing VM/environment or provision a new one.
pub async fn api_list_infra_environments(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let infra = state.store.get_managed_infra(&id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{id}' not found") })),
        )
    })?;

    if is_self_machine_infra(&state, &infra) {
        return Ok(Json(json!({
            "ok": true,
            "infra_id": infra.id,
            "name": infra.name,
            "mode": infra.mode,
            "allocation_mode": infra.allocation_mode,
            "environments": [],
        })));
    }

    let resolved_base = resolve_active_infra_base_url(&state, &infra).await;
    let base = resolved_base.trim_end_matches('/');
    // Guard against metadata SSRF and cross-origin redirect theft of forwarded Bearer tokens.
    crate::extensions::validate_outbound_http_url(base, &[]).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("invalid infra endpoint URL: {e}") })),
        )
    })?;

    let effective_mode = effective_infra_auth_mode(&infra);
    let (pinned_client, transport_verified) =
        match resolve_verified_infra_client_and_mode(&infra, base, std::time::Duration::from_secs(6))
            .await
        {
            Ok(pair) => pair,
            Err(warning) => {
                return Ok(Json(json!({
                    "ok": true,
                    "infra_id": infra.id,
                    "name": infra.name,
                    "mode": infra.mode,
                    "allocation_mode": infra.allocation_mode,
                    "environments": [],
                    "warning": warning,
                })));
            }
        };
    let client = match pinned_client {
        Some(c) => c,
        None => {
            crate::net_security::build_lan_http_client(std::time::Duration::from_secs(6), false)
                .map_err(|e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "ok": false, "error": format!("http client: {e}") })),
                    )
                })?
        }
    };

    let caller_bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    // Gate forwarded caller credentials strictly on verified OIDC transport on BOTH attempt 1
    // and 401 retry so caller tokens can never leak over plaintext LAN/public HTTP.
    let safe_caller_bearer = if transport_verified {
        caller_bearer.clone()
    } else {
        None
    };
    let caller_oidc_jwt = safe_caller_bearer
        .as_deref()
        .filter(|t| t.split('.').count() == 3 && !crate::auth::jwt_is_expired(t))
        .map(String::from);

    let mut token = resolve_infra_auth_token_with_verified_transport(
        &state,
        &infra,
        false,
        transport_verified,
    )
    .await
    .or_else(|| caller_oidc_jwt.clone())
    .or_else(|| safe_caller_bearer.clone());
    let url = format!("{base}/infra/v1/environments");
    let mut req = client.get(&url);
    if let Some(ref t) = token {
        req = req.bearer_auth(t);
    }
    let mut resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(Json(json!({
                "ok": true,
                "infra_id": infra.id,
                "name": infra.name,
                "mode": infra.mode,
                "allocation_mode": infra.allocation_mode,
                "environments": [],
                "warning": format!("Unable to reach '{}': {e}", infra.name),
            })));
        }
    };

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && effective_mode == InfraAuthMode::Oidc
        && transport_verified
    {
        let prev_token = token.clone();
        let refreshed = resolve_infra_auth_token_with_verified_transport(
            &state,
            &infra,
            true,
            transport_verified,
        )
        .await;
        token = match refreshed {
            Some(ref t)
                if Some(t.as_str()) != prev_token.as_deref() && !crate::auth::jwt_is_expired(t) =>
            {
                Some(t.clone())
            }
            _ => caller_oidc_jwt
                .clone()
                .or(refreshed)
                .or_else(|| safe_caller_bearer.clone()),
        };
        let mut retry = client.get(&url);
        if let Some(ref t) = token {
            retry = retry.bearer_auth(t);
        }
        if let Ok(r2) = retry.send().await {
            resp = r2;
        }
    }

    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Ok(Json(json!({
            "ok": true,
            "infra_id": infra.id,
            "name": infra.name,
            "mode": infra.mode,
            "allocation_mode": infra.allocation_mode,
            "environments": [],
            "warning": format!("Infra '{}' returned HTTP {code}: {}", infra.name, body.trim()),
        })));
    }

    let raw: Value = crate::peer_federation::read_bounded_json(
        resp,
        crate::peer_federation::MAX_PEER_LIST_JSON_BYTES,
    )
    .await
    .unwrap_or_else(|_| json!([]));
    let envs = if let Some(arr) = raw.as_array() {
        arr.clone()
    } else if let Some(arr) = raw.get("environments").and_then(|v| v.as_array()) {
        arr.clone()
    } else {
        Vec::new()
    };

    Ok(Json(json!({
        "ok": true,
        "infra_id": infra.id,
        "name": infra.name,
        "mode": infra.mode,
        "allocation_mode": infra.allocation_mode,
        "environments": envs,
    })))
}

/// Provision an environment (or reuse an existing one) + session on a remote healthy `ae-infra` instance.
/// Returns `(environment_id, Option<remote_session_id>)`.
pub async fn remote_infra_provision_session(
    state: &AppState,
    infra: &ManagedInfraSpec,
    session_name: &str,
    runtime_label: &str,
    project_id: Option<&str>,
    allocation_mode: Option<metrodeck_protocol::SessionAllocationMode>,
    existing_env_id: Option<&str>,
    workspace_seed: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let resolved_base = resolve_active_infra_base_url(state, infra).await;
    let base = resolved_base.trim_end_matches('/');
    crate::extensions::validate_outbound_http_url(base, &[])
        .map_err(|e| format!("invalid infra endpoint URL: {e}"))?;
    let effective_auth = effective_infra_auth_mode(infra);
    let (pinned_client, transport_verified) =
        resolve_verified_infra_client_and_mode(infra, base, std::time::Duration::from_secs(12))
            .await?;
    let client = match pinned_client {
        Some(c) => c,
        None => {
            crate::net_security::build_lan_http_client(std::time::Duration::from_secs(12), false)
                .map_err(|e| format!("http client: {e}"))?
        }
    };
    let mut token = resolve_infra_auth_token_with_verified_transport(
        state,
        infra,
        false,
        transport_verified,
    )
    .await;

    let trimmed_existing = existing_env_id
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (env_id, session_env_payload) = if let Some(eid) = trimmed_existing {
        if eid == "host-default" {
            ("host-default".to_string(), Value::Null)
        } else {
            (eid.to_string(), json!(eid))
        }
    } else {
        let mut labels = serde_json::Map::new();
        labels.insert("runtime".into(), json!(runtime_label));
        if let Some(pid) = project_id {
            labels.insert("project_id".into(), json!(pid));
        }
        let mut config = serde_json::Map::new();
        if let Some(seed) = workspace_seed.map(str::trim).filter(|s| !s.is_empty()) {
            labels.insert("workspace_seed".into(), json!(seed));
            config.insert("workspace_seed".into(), json!(seed));
            if seed.starts_with("http://")
                || seed.starts_with("https://")
                || seed.starts_with("ssh://")
                || seed.starts_with("git@")
            {
                config.insert("git_repo_url".into(), json!(seed));
            } else {
                config.insert("workspace_path".into(), json!(seed));
            }
        }

        let env_body = json!({
            "name": session_name,
            "allocation_mode": allocation_mode.unwrap_or(infra.allocation_mode),
            "labels": labels,
            "config": config,
        });
        let env_url = format!("{base}/infra/v1/environments");
        let mut env_req = client.post(&env_url).json(&env_body);
        if let Some(ref t) = token {
            env_req = env_req.bearer_auth(t);
        }
        let mut env_resp = match env_req.send().await {
            Ok(r) => r,
            Err(e) => {
                mark_infra_health_if_changed(state, infra, HealthState::Offline).await;
                return Err(format!("infra_unreachable: remote infra '{}' unreachable: {e}", infra.name));
            }
        };
        if env_resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && effective_auth == InfraAuthMode::Oidc
            && transport_verified
        {
            token = resolve_infra_auth_token_with_verified_transport(
                state,
                infra,
                true,
                transport_verified,
            )
            .await;
            let mut retry = client.post(&env_url).json(&env_body);
            if let Some(ref t) = token {
                retry = retry.bearer_auth(t);
            }
            env_resp = match retry.send().await {
                Ok(r) => r,
                Err(e) => {
                    mark_infra_health_if_changed(state, infra, HealthState::Offline).await;
                    return Err(format!("infra_unreachable: remote infra '{}' unreachable: {e}", infra.name));
                }
            };
        }
        if !env_resp.status().is_success() {
            let code = env_resp.status();
            let text = env_resp.text().await.unwrap_or_default();
            if code == reqwest::StatusCode::UNAUTHORIZED && effective_auth == InfraAuthMode::Oidc {
                return Err(format!(
                    "remote infra '{}' rejected environment spawn (HTTP {code}): {text} — sign in again in Settings -> Account to refresh your OIDC session",
                    infra.name
                ));
            }
            return Err(format!(
                "remote infra '{}' rejected environment spawn (HTTP {code}): {text}",
                infra.name
            ));
        }
        let env_val: Value = crate::peer_federation::read_bounded_json(
            env_resp,
            crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
        )
        .await
        .map_err(|e| format!("invalid remote environment response: {e}"))?;
        let created_id = env_val
            .get("id")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| "remote infra response missing environment id".to_string())?;
        (created_id.clone(), json!(created_id))
    };

    // Register the session handle on the remote `ae-infra` (use a tight per-request timeout when
    // creating a brand-new environment while reusing the verified/pinned `client`).
    let sess_timeout = if trimmed_existing.is_some() {
        std::time::Duration::from_secs(8)
    } else {
        std::time::Duration::from_secs(3)
    };
    let sess_url = format!("{base}/infra/v1/sessions");
    let sess_body = json!({
        "name": session_name,
        "environment_id": session_env_payload,
        "command": runtime_label,
    });
    let mut sess_req = client.post(&sess_url).timeout(sess_timeout).json(&sess_body);
    if let Some(ref t) = token {
        sess_req = sess_req.bearer_auth(t);
    }
    let mut sess_resp = sess_req.send().await;
    if let Ok(ref r) = sess_resp {
        if r.status() == reqwest::StatusCode::UNAUTHORIZED
            && effective_auth == InfraAuthMode::Oidc
            && transport_verified
        {
            token = resolve_infra_auth_token_with_verified_transport(
                state,
                infra,
                true,
                transport_verified,
            )
            .await;
            let mut retry = client.post(&sess_url).timeout(sess_timeout).json(&sess_body);
            if let Some(ref t) = token {
                retry = retry.bearer_auth(t);
            }
            sess_resp = retry.send().await;
        }
    }

    let remote_sess_id = match sess_resp {
        Ok(r) if r.status().is_success() => crate::peer_federation::read_bounded_json::<Value>(
            r,
            crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
        )
        .await
        .ok()
        .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(String::from)),
        Ok(r) if trimmed_existing.is_some() => {
            let code = r.status();
            let text = r.text().await.unwrap_or_default();
            return Err(format!(
                "remote infra '{}' rejected session in environment '{}' (HTTP {code}): {text}",
                infra.name, env_id
            ));
        }
        _ => None,
    };

    Ok((env_id, remote_sess_id))
}

/// Tear down a provisioned environment on a remote `ae-infra` when an agent shuts down.
pub async fn remote_infra_destroy_environment(state: &AppState, infra_id: &str, env_id: &str) {
    let Ok(safe_env_id) = crate::net_security::validate_url_path_segment("env_id", env_id) else {
        tracing::warn!(
            infra_id = %infra_id,
            env_id = %env_id,
            "Refusing remote_infra_destroy_environment with invalid env_id path segment"
        );
        return;
    };
    let Ok(infra) = state.store.get_managed_infra(infra_id) else {
        return;
    };
    if infra.mode == ManagedInfraMode::LocalHosted || infra.id == "local-pc" {
        return;
    }
    let resolved_base = resolve_active_infra_base_url(state, &infra).await;
    let base = resolved_base.trim_end_matches('/');
    if crate::extensions::validate_outbound_http_url(base, &[]).is_err() {
        tracing::warn!(
            infra_id = %infra.id,
            endpoint = %base,
            "Refusing remote_infra_destroy_environment for blocked outbound URL"
        );
        return;
    }
    let effective_auth = effective_infra_auth_mode(&infra);
    let Ok((pinned_client, transport_verified)) =
        resolve_verified_infra_client_and_mode(&infra, base, std::time::Duration::from_secs(8))
            .await
    else {
        return;
    };
    let client = match pinned_client {
        Some(c) => c,
        None => {
            let Ok(c) = crate::net_security::build_lan_http_client(
                std::time::Duration::from_secs(8),
                false,
            ) else {
                return;
            };
            c
        }
    };
    let token = resolve_infra_auth_token_with_verified_transport(
        state,
        &infra,
        false,
        transport_verified,
    )
    .await;
    let url = format!("{base}/infra/v1/environments/{safe_env_id}");
    let mut req = client.delete(&url);
    if let Some(ref t) = token {
        req = req.bearer_auth(t);
    }
    if let Ok(resp) = req.send().await {
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && effective_auth == InfraAuthMode::Oidc
            && transport_verified
        {
            if let Some(fresh) = resolve_infra_auth_token_with_verified_transport(
                state,
                &infra,
                true,
                transport_verified,
            )
            .await
            {
                if Some(fresh.as_str()) != token.as_deref() {
                    let _ = client.delete(&url).bearer_auth(fresh).send().await;
                }
            }
        }
    }
}

async fn mark_infra_health_if_changed(
    state: &AppState,
    infra: &ManagedInfraSpec,
    next_health: HealthState,
) {
    mark_infra_health_and_version_if_changed(state, infra, next_health, None).await;
}

async fn mark_infra_health_and_version_if_changed(
    state: &AppState,
    infra: &ManagedInfraSpec,
    next_health: HealthState,
    probed_version: Option<String>,
) {
    let health_changed = infra.health != next_health;
    let version_changed = probed_version
        .as_deref()
        .is_some_and(|v| infra.version.as_deref() != Some(v));
    if !health_changed && !version_changed {
        return;
    }
    let mut updated = infra.clone();
    updated.health = next_health;
    if let Some(v) = probed_version {
        updated.version = Some(v);
    }
    if next_health == HealthState::Healthy {
        updated.last_seen_at = Some(Utc::now());
    }
    updated.updated_at = Utc::now();
    // Only update if the Infra still exists — NEVER resurrect an Infra deleted during the probe!
    if let Ok(Some((saved, _))) = state.store.update_managed_infra_if_exists(updated) {
        if health_changed {
            let _ = state.store.append_event(
                "infra.health_changed",
                Some(saved.id.clone()),
                None,
                json!({
                    "infra_id": saved.id,
                    "name": saved.name,
                    "health": saved.health,
                }),
            );
            if next_health == HealthState::Healthy {
                let _ = crate::engine::drain_prompts_waiting_for_infra(state, &saved.id).await;
            }
        }
    }
}

/// Fast pre-flight reachability verification used before spawning a session on a remote Infra.
pub async fn verify_infra_online_fast(state: &AppState, infra: &ManagedInfraSpec) -> bool {
    if is_self_machine_infra(state, infra) {
        return true;
    }
    // `/infra/v1/info` is public discovery — probing without a bearer token avoids spurious
    // plaintext-LAN OIDC warnings while still selecting the preferred secure endpoint.
    let probed_info = probe_remote_infra_endpoints(infra, None, std::time::Duration::from_secs(4))
        .await
        .ok()
        .map(|(_, info)| info);
    let ok = probed_info.is_some();
    let next_health = if ok {
        HealthState::Healthy
    } else {
        HealthState::Offline
    };
    let mut probed_version = probed_info.as_ref().and_then(extract_probed_version);
    // Legacy standalone `ae-infra` on :8430 reports `0.1.0`; never let it overwrite a higher
    // unified Core Daemon version (e.g. `0.4.2`) or trigger false `0.1.0 -> 0.4.2` auto-syncs.
    if probed_version.as_deref() == Some("0.1.0")
        && infra.metadata.contains_key("daemon_endpoints")
        && infra.version.as_deref().is_some_and(|cur| cur != "0.1.0")
    {
        probed_version = None;
    }
    mark_infra_health_and_version_if_changed(state, infra, next_health, probed_version).await;
    ok
}

/// Fetch live `/infra/v1/telemetry` from a remote machine using its best active secure route
/// (Tailscale/HTTPS for OIDC peers, LAN otherwise) with DNS-pinned OIDC transport and automatic
/// OIDC refresh retry. Fails closed if OIDC transport verification or pinned client build fails.
pub(crate) async fn fetch_remote_infra_telemetry_for_spec(
    state: &AppState,
    spec: &ManagedInfraSpec,
    client: &reqwest::Client,
) -> Option<(ComputeTelemetry, Value)> {
    let base = resolve_active_infra_base_url(state, spec).await;
    if base.is_empty() || (!base.starts_with("http://") && !base.starts_with("https://")) {
        return None;
    }
    let (pinned_client, transport_verified) =
        resolve_verified_infra_client_and_mode(spec, &base, std::time::Duration::from_secs(4))
            .await
            .ok()?;
    let effective_client = pinned_client.as_ref().unwrap_or(client);
    let token = resolve_infra_auth_token_with_verified_transport(
        state,
        spec,
        false,
        transport_verified,
    )
    .await;
    let mut res =
        fetch_remote_infra_telemetry_with_client(effective_client, &base, token.as_deref()).await;
    if res.is_err() && effective_infra_auth_mode(spec) == InfraAuthMode::Oidc {
        if let Ok(Some(fresh_tok)) = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            resolve_infra_auth_token_with_verified_transport(
                state,
                spec,
                true,
                transport_verified,
            ),
        )
        .await
        {
            res = fetch_remote_infra_telemetry_with_client(
                effective_client,
                &base,
                Some(fresh_tok.as_str()),
            )
            .await;
        }
    }
    let raw = res.ok()?;
    let compute: ComputeTelemetry = raw
        .get("compute")
        .and_then(|c| serde_json::from_value(c.clone()).ok())
        .or_else(|| serde_json::from_value(raw.clone()).ok())?;
    Some((compute, raw))
}

/// Persist a refreshed telemetry snapshot into SQLite when none exists yet or the existing
/// snapshot is older than 60s (keeps Dashboard & MCP tools live without flooding `events`).
pub(crate) fn maybe_persist_infra_telemetry_snapshot(
    state: &AppState,
    spec: &ManagedInfraSpec,
    compute: &ComputeTelemetry,
    raw: &Value,
    existing_observed_at: Option<chrono::DateTime<Utc>>,
) {
    let should_persist = existing_observed_at
        .map(|ts| Utc::now().signed_duration_since(ts).num_seconds() >= 60)
        .unwrap_or(true);
    if !should_persist {
        return;
    }
    let ups = raw
        .get("ups")
        .and_then(|u| serde_json::from_value(u.clone()).ok());
    let kind = match spec.mode {
        ManagedInfraMode::ControlPlane => InfraKind::ProxmoxNode,
        ManagedInfraMode::LocalHosted | ManagedInfraMode::HostNode => InfraKind::HomelabHost,
    };
    let _ = state.store.upsert_infra_snapshot_quiet(InfraTelemetryIngest {
        node_id: spec.id.clone(),
        name: spec.name.clone(),
        kind,
        health: Some(HealthState::Healthy),
        compute: Some(compute.clone()),
        ups,
        labels: spec.metadata.clone(),
        extra: raw.clone(),
    });
}

fn shared_telemetry_http_client() -> Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::net_security::build_lan_http_client(std::time::Duration::from_secs(3), false)
        })
        .clone()
}

async fn sample_local_and_remote_telemetry_once(state: &AppState) {
    let local_telemetry = tokio::task::spawn_blocking(collect_local_compute_telemetry)
        .await
        .ok();
    if let Some(ref t) = local_telemetry {
        state.compute.record_telemetry_sample("local-pc", t, Utc::now());
    }

    let Ok(client) = shared_telemetry_http_client() else {
        return;
    };
    let infras = state.store.list_managed_infras().unwrap_or_default();
    let existing_snaps: std::collections::HashMap<String, chrono::DateTime<Utc>> = state
        .store
        .list_infra_snapshots()
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.node_id, s.observed_at))
        .collect();

    let mut set = tokio::task::JoinSet::new();
    for mut infra in infras {
        if is_self_machine_infra(state, &infra) {
            let was_offline = infra.health != HealthState::Healthy;
            let version_changed = sync_explicit_self_version(&mut infra);
            if was_offline || version_changed {
                infra.health = HealthState::Healthy;
                infra.last_seen_at = Some(Utc::now());
                infra.updated_at = Utc::now();
                let infra_id = infra.id.clone();
                let _ = state.store.update_managed_infra_if_exists(infra);
                if was_offline {
                    let _ = crate::engine::drain_prompts_waiting_for_infra(state, &infra_id).await;
                }
            }
            continue;
        }
        let st = state.clone();
        let cl = client.clone();
        let prev_obs = existing_snaps.get(&infra.id).copied();
        set.spawn(async move {
            let online = verify_infra_online_fast(&st, &infra).await;
            if !online {
                return;
            }
            if let Some((compute, raw)) = fetch_remote_infra_telemetry_for_spec(&st, &infra, &cl).await {
                st.compute
                    .record_telemetry_sample(&infra.id, &compute, Utc::now());
                maybe_persist_infra_telemetry_snapshot(&st, &infra, &compute, &raw, prev_obs);
            }
        });
    }
    while set.join_next().await.is_some() {}
}

/// Lightweight background Infra heartbeat & telemetry sampler (runs every 30s, plus an early
/// startup warm-up) so Desktop & Android stay converged on Infra connectivity, auto-drain queued
/// prompts on reconnect, and keep the Machines resource utilization graph populated immediately.
pub fn spawn_infra_health_watcher(state: AppState) {
    tokio::spawn(async move {
        // Early warm-up so local + reachable peer telemetry (e.g. homelab) is populated immediately
        // when the user opens the Machines page after launch.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        sample_local_and_remote_telemetry_once(&state).await;

        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip immediate tick since warm-up just ran
        interval.tick().await;
        loop {
            interval.tick().await;
            // Re-reconcile peer listener & hosted machine endpoints on a blocking thread so
            // synchronous `ip`/`ifconfig` probes never stall Tokio async workers.
            let state_bg = state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                state_bg.peer_listener.reconcile(&state_bg);
                let local_cfg = get_local_infra_config(&state_bg);
                if local_cfg.enabled || !is_loopback_bind_addr_str(&state_bg.config.bind_addr) {
                    let _ = upsert_local_hosted_infra_records(&state_bg, &local_cfg);
                }
            })
            .await;
            sample_local_and_remote_telemetry_once(&state).await;
        }
    });
}

/// RAII SSH authentication bundle for 1-click SSH install (supports password via `SSH_ASKPASS`,
/// linked Vault SSH keys, inline PEM keys, passphrase-protected keys, or host default keys).
/// Automatically removes all ephemeral key/askpass files when dropped.
struct SshInstallAuth {
    effective_key_path: Option<String>,
    ephemeral_key_file: Option<PathBuf>,
    askpass_script: Option<PathBuf>,
    askpass_secret: Option<String>,
    password_mode: bool,
    linked_secret_id: Option<String>,
}

impl Drop for SshInstallAuth {
    fn drop(&mut self) {
        if let Some(ref p) = self.ephemeral_key_file {
            let _ = std::fs::remove_file(p);
        }
        if let Some(ref p) = self.askpass_script {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl SshInstallAuth {
    fn apply_common(&self, cmd: &mut Command, port_flag: &str, port: u16) {
        cmd.stdin(Stdio::null());
        cmd.args([
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=accept-new",
            port_flag,
            &port.to_string(),
        ]);
        if self.password_mode {
            cmd.args([
                "-o",
                "BatchMode=no",
                "-o",
                "PubkeyAuthentication=no",
                "-o",
                "PreferredAuthentications=password,keyboard-interactive",
            ]);
            if let (Some(script), Some(secret)) = (&self.askpass_script, &self.askpass_secret) {
                cmd.env("SSH_ASKPASS", script)
                    .env("SSH_ASKPASS_REQUIRE", "force")
                    .env("DISPLAY", "ae-askpass")
                    .env("AE_SSH_ASKPASS_SECRET", secret);
            }
        } else if let Some(ref key) = self.effective_key_path {
            cmd.args(["-i", key.as_str(), "-o", "IdentitiesOnly=yes"]);
            if let (Some(script), Some(secret)) = (&self.askpass_script, &self.askpass_secret) {
                cmd.args(["-o", "BatchMode=no"]);
                cmd.env("SSH_ASKPASS", script)
                    .env("SSH_ASKPASS_REQUIRE", "force")
                    .env("DISPLAY", "ae-askpass")
                    .env("AE_SSH_ASKPASS_SECRET", secret);
            } else {
                cmd.args(["-o", "BatchMode=yes"]);
            }
        } else {
            cmd.args(["-o", "BatchMode=yes"]);
        }
    }
}

fn expand_tilde_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{}/{rest}", home.trim_end_matches('/'));
        }
    }
    trimmed.to_string()
}

/// Generate a dedicated Ed25519 keypair, install its public key into `~/.ssh/authorized_keys`
/// on the remote host via the active SSH auth, and save the private key in the isolated Vault.
async fn bootstrap_remote_ssh_key(
    state: &AppState,
    auth: &SshInstallAuth,
    infra_id: &str,
    infra_name: &str,
    target: &str,
    port: u16,
    vault_source: metrodeck_protocol::SecretSource,
    vault_target: Option<&str>,
) -> Result<(String, String, Option<String>), String> {
    let tmp_dir = crate::secrets::ephemeral_ssh_dir(state);
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("mkdir tmp key dir: {e}"))?;
    let base = tmp_dir.join(format!("gen_{}", uuid::Uuid::now_v7().simple()));
    let pub_path = PathBuf::from(format!("{}.pub", base.display()));

    let comment = format!("metrodeck@{}", infra_name.trim().replace(' ', "-"));
    let keygen_out = Command::new("ssh-keygen")
        .args([
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            &comment,
            "-f",
            &base.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("ssh-keygen unavailable: {e}"))?;
    if !keygen_out.status.success() {
        let _ = std::fs::remove_file(&base);
        let _ = std::fs::remove_file(&pub_path);
        return Err(format!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&keygen_out.stderr).trim()
        ));
    }

    let priv_pem = std::fs::read_to_string(&base)
        .map_err(|e| format!("read generated private key: {e}"))?;
    let pub_line = std::fs::read_to_string(&pub_path)
        .map_err(|e| format!("read generated public key: {e}"))?
        .trim()
        .to_string();
    let _ = std::fs::remove_file(&base);
    let _ = std::fs::remove_file(&pub_path);

    let target = validate_ssh_target(target)?;
    let escaped_pub = shell_single_quote(&pub_line)?;
    let install_pub_cmd = format!(
        "mkdir -p ~/.ssh && chmod 700 ~/.ssh && touch ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys && (grep -qxF {escaped_pub} ~/.ssh/authorized_keys || printf '%s\\n' {escaped_pub} >> ~/.ssh/authorized_keys)"
    );
    let mut ssh = Command::new("ssh");
    auth.apply_common(&mut ssh, "-p", port);
    ssh.arg("--").arg(target).arg(&install_pub_cmd);
    let out = ssh
        .output()
        .await
        .map_err(|e| format!("install public key over ssh failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "remote authorized_keys update failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let key_label = format!("{} SSH Key", infra_name.trim());
    let saved = crate::secrets::save_host_broker_ssh_key_to_vault(
        state,
        vault_source,
        &key_label,
        target,
        Some(infra_id),
        &priv_pem,
        vault_target,
    )
    .await?;
    Ok((saved.id, saved.name, saved.external_ref))
}

/// `POST /api/v1/infras/install/ssh` — 1-Click SSH Auto-Install of `ae-infra` onto a remote host.
pub async fn api_install_infra_ssh(
    State(state): State<AppState>,
    Json(req): Json<InstallInfraSshRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    run_install_infra_ssh(state, req, None).await
}

async fn resolve_control_plane_hub_url(state: &AppState) -> String {
    if let Ok(local_spec) = state.store.get_managed_infra("local-pc") {
        let mut candidates = local_spec.endpoints.clone();
        candidates.sort_by_key(|e| e.priority);
        for ep in candidates {
            let u = ep.url.trim().trim_end_matches('/');
            if !u.is_empty()
                && !u.contains("127.0.0.1")
                && !u.contains("localhost")
                && !u.contains("[::1]")
            {
                return u.to_string();
            }
        }
        let ep = local_spec.endpoint.trim().trim_end_matches('/');
        if !ep.is_empty()
            && !ep.contains("127.0.0.1")
            && !ep.contains("localhost")
        {
            return ep.to_string();
        }
    }
    let spi = state.config.spi_base_url.trim().trim_end_matches('/');
    if let Some(stripped) = spi.strip_suffix("/spi/lockai") {
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }
    "http://127.0.0.1:8420".to_string()
}

/// Mint a per-infra rotating lease on the control plane and write `~/.config/metrodeck/hub-lease.json`
/// (`0600`) onto the remote machine over SSH stdin (never exposing the token in CLI args or `ps`).
async fn provision_remote_rotating_lease(
    state: &AppState,
    ssh_auth: &SshInstallAuth,
    infra_id: &str,
    infra_name: &str,
    ssh_target: &str,
    ssh_port: u16,
) -> Result<(String, String), String> {
    let hub_url = resolve_control_plane_hub_url(state).await;
    let issued = crate::infra_leases::issue_infra_lease_internal(
        state,
        infra_id,
        metrodeck_protocol::IssueInfraLeaseRequest {
            label: Some(format!("{infra_name} auto-provisioned lease")),
            allowed_project_ids: vec![],
            allowed_secret_ids: vec![],
            allowed_scopes: vec!["secrets:read".to_string()],
            access_ttl_secs: None,
            refresh_ttl_secs: None,
        },
    )?;

    let payload = crate::infra_leases::StoredHubLeaseFile {
        hub_url: hub_url.clone(),
        infra_id: Some(infra_id.to_string()),
        family_id: Some(issued.family.family_id.clone()),
        refresh_token: issued.refresh_token,
        updated_at: Some(Utc::now()),
    };
    let json_bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|e| format!("serialize hub-lease.json: {e}"))?;

    let ssh_target = validate_ssh_target(ssh_target)?;
    let mut ssh = Command::new("ssh");
    ssh_auth.apply_common(&mut ssh, "-p", ssh_port);
    ssh.arg("--")
        .arg(ssh_target)
        .arg("umask 077 && mkdir -p ~/.config/metrodeck && cat > ~/.config/metrodeck/hub-lease.json && chmod 600 ~/.config/metrodeck/hub-lease.json")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = ssh
        .spawn()
        .map_err(|e| format!("spawn ssh for hub-lease provisioning: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        stdin
            .write_all(&json_bytes)
            .await
            .map_err(|e| format!("write hub-lease.json to remote stdin: {e}"))?;
        let _ = stdin.shutdown().await;
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| format!("wait ssh hub-lease provisioning: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "remote hub-lease write exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok((issued.family.family_id, hub_url))
}

async fn run_install_infra_ssh(
    state: AppState,
    req: InstallInfraSshRequest,
    existing_infra_id: Option<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let target = validate_ssh_target(&req.ssh_target)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?
        .to_string();

    let existing_spec = existing_infra_id
        .as_deref()
        .and_then(|eid| state.store.get_managed_infra(eid).ok());

    let effective_auth_mode = if req.use_account_oidc {
        InfraAuthMode::Oidc
    } else {
        req.auth_mode
    };
    let effective_oidc = if req.use_account_oidc || effective_auth_mode == InfraAuthMode::Oidc {
        req.oidc
            .clone()
            .or_else(|| resolve_account_oidc_settings(&state))
    } else {
        req.oidc.clone()
    };

    let id = existing_infra_id
        .clone()
        .unwrap_or_else(|| metrodeck_protocol::unique_id(&req.name, "infra"));
    let pairing_token = if effective_auth_mode == InfraAuthMode::PairingToken {
        if let Some(existing_tok) = load_infra_token(&state, &id) {
            Some(existing_tok)
        } else {
            let tok = generate_csprng_pairing_token().map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
            save_infra_token(&state, &id, &tok).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
            Some(tok)
        }
    } else {
        None
    };

    let mode_str = match req.mode {
        ManagedInfraMode::ControlPlane => "control-plane",
        ManagedInfraMode::HostNode | ManagedInfraMode::LocalHosted => "host-node",
    };
    let auth_str = match effective_auth_mode {
        InfraAuthMode::Disabled => "disabled",
        InfraAuthMode::PairingToken => "pairing-token",
        InfraAuthMode::Oidc => "oidc",
    };
    let oidc_cli_args = format_oidc_cli_args(effective_oidc.as_ref())
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
    let pub_cli_arg = match req.public_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) => format!(
            " --public-url {}",
            shell_single_quote(u)
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?
        ),
        None => String::new(),
    };
    let has_method = |m: &str| {
        req.connectivity_methods
            .iter()
            .any(|x| x.trim().eq_ignore_ascii_case(m))
    };
    let use_tailscale = req.enable_tailscale
        || req.connectivity == InfraConnectivityMode::Tailscale
        || has_method("tailscale");
    let use_netbird = req.enable_netbird
        || req.connectivity == InfraConnectivityMode::Netbird
        || has_method("netbird");
    let use_lan = req.connectivity == InfraConnectivityMode::LanOnly
        || has_method("lan")
        || req.connectivity_methods.is_empty();
    let open_port = req.open_firewall_port
        || req.connectivity == InfraConnectivityMode::PublicPort
        || has_method("public_port");
    let preferred_conn = req
        .preferred_connectivity
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if use_netbird && !use_tailscale {
                "netbird".into()
            } else if use_tailscale {
                "tailscale".into()
            } else if use_netbird {
                "netbird".into()
            } else if open_port {
                "public_port".into()
            } else {
                "lan".into()
            }
        });

    // Build deterministic remote bootstrap script (works both with local prebuilt `ae-infra` via scp
    // or with an install.sh bootstrap on the target host).
    let host_only = target.rsplit('@').next().unwrap_or(&target);
    let endpoint = format!("http://{host_only}:{}", req.infra_port);
    let install_started_at = Utc::now();
    let created_at = existing_spec
        .as_ref()
        .map(|s| s.created_at)
        .unwrap_or(install_started_at);
    let preserved_strict_mode = existing_spec.as_ref().map(|s| s.strict_mode).unwrap_or(false);
    let initial_ssh_secret_id = req
        .ssh_secret_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut initial_metadata = existing_spec
        .as_ref()
        .map(|s| s.metadata.clone())
        .unwrap_or_default();
    initial_metadata.insert("ssh_target".into(), target.clone());
    initial_metadata.insert("ssh_port".into(), req.ssh_port.to_string());
    initial_metadata.insert("ups_enabled".into(), req.enable_ups.to_string());
    initial_metadata.insert("tailscale".into(), use_tailscale.to_string());
    initial_metadata.insert("netbird".into(), use_netbird.to_string());
    initial_metadata.insert("lan".into(), use_lan.to_string());
    initial_metadata.insert("open_firewall_port".into(), open_port.to_string());
    initial_metadata.insert("preferred_connectivity".into(), preferred_conn.clone());
    if !req.connectivity_methods.is_empty() {
        initial_metadata.insert(
            "connectivity_methods".into(),
            req.connectivity_methods.join(","),
        );
    }
    if let Some(ref sid) = initial_ssh_secret_id {
        initial_metadata.insert("ssh_secret_id".into(), sid.clone());
    }

    // Persist station IMMEDIATELY before SSH begins so it appears as "Installing" and survives failures/retries.
    let installing_spec = ManagedInfraSpec {
        id: id.clone(),
        name: req.name.trim().to_string(),
        mode: req.mode,
        endpoint: existing_spec
            .as_ref()
            .map(|s| s.endpoint.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| endpoint.clone()),
        endpoints: existing_spec
            .as_ref()
            .map(|s| s.endpoints.clone())
            .unwrap_or_default(),
        connectivity: req.connectivity,
        auth_mode: effective_auth_mode,
        oidc: effective_oidc.clone(),
        allocation_mode: req.allocation_mode,
        drivers: existing_spec
            .as_ref()
            .map(|s| s.drivers.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| vec!["local".into()]),
        has_credentials: pairing_token.is_some(),
        health: HealthState::Unknown,
        version: existing_spec.as_ref().and_then(|s| s.version.clone()),
        last_seen_at: existing_spec.as_ref().and_then(|s| s.last_seen_at),
        setup_state: Some(InfraSetupState::Installing),
        setup_error: None,
        setup_steps: vec![format!("Starting SSH installation to {target}...")],
        last_setup_at: Some(install_started_at),
        strict_mode: preserved_strict_mode,
        ssh_target: Some(target.clone()),
        ssh_port: Some(req.ssh_port),
        ssh_secret_id: initial_ssh_secret_id.clone(),
        compute_policy: existing_spec
            .as_ref()
            .map(|s| s.compute_policy.clone())
            .unwrap_or_default(),
        tags: req.tags.clone(),
        metadata: initial_metadata.clone(),
        created_at,
        updated_at: install_started_at,
    };
    let _ = state.store.upsert_managed_infra(installing_spec);
    let _ = state.store.append_event(
        "infra.audit",
        Some(id.clone()),
        None,
        json!({
            "action": if existing_infra_id.is_some() { "install_retry_started" } else { "install_started" },
            "infra_id": id,
            "name": req.name.trim(),
            "ssh_target": target,
            "ssh_port": req.ssh_port,
            "setup_state": "installing",
        }),
    );
    crate::storage_sync::mark_storage_dirty("infra_install_start");

    let mut steps: Vec<String> = Vec::new();
    let mut ssh_ok = false;
    let mut setup_error_msg: Option<String> = None;
    let mut provisioned_lease_family_id: Option<String> = None;

    // Resolve SSH authentication:
    // 1. Explicit password mode (`ssh_auth_mode == "password"` or `ssh_password` provided)
    // 2. Inline pasted/uploaded private key (`ssh_private_key`), optionally saved to Vault
    // 3. Explicit linked Vault SSH key (`ssh_secret_id`)
    // 4. Explicit local filesystem key path (`ssh_key_path`)
    // 5. Auto-matched Vault SSH key by host hint, or host default SSH agent/keys
    let ssh_password = req
        .ssh_password
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let ssh_passphrase = req
        .ssh_key_passphrase
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let requested_ssh_mode = req
        .ssh_auth_mode
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| {
            if ssh_password.is_some() {
                "password".into()
            } else if req.ssh_secret_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                || req.ssh_private_key.as_deref().is_some_and(|s| !s.trim().is_empty())
                || req.ssh_key_path.as_deref().is_some_and(|s| !s.trim().is_empty())
            {
                "ssh_key".into()
            } else {
                "auto".into()
            }
        });

    let mut ssh_auth = SshInstallAuth {
        effective_key_path: None,
        ephemeral_key_file: None,
        askpass_script: None,
        askpass_secret: None,
        password_mode: false,
        linked_secret_id: initial_ssh_secret_id.clone(),
    };

    let vault_dest = req
        .ssh_key_vault_source
        .unwrap_or(metrodeck_protocol::SecretSource::LocalVault);
    let vault_target_opt = req
        .ssh_key_vault_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if requested_ssh_mode == "password" {
        if let Some(pw) = ssh_password {
            match crate::secrets::write_ephemeral_ssh_askpass(&state) {
                Ok(askpass) => {
                    ssh_auth.password_mode = true;
                    ssh_auth.askpass_script = Some(askpass);
                    ssh_auth.askpass_secret = Some(pw);
                    steps.push("Authenticating via transient SSH password (SSH_ASKPASS)".into());
                }
                Err(e) => {
                    setup_error_msg = Some(e.clone());
                    steps.push(format!("Failed to prepare SSH password helper: {e}"));
                }
            }
        } else {
            let msg = "SSH password is required when Password authentication is selected.".to_string();
            setup_error_msg = Some(msg.clone());
            steps.push(msg);
        }
    } else if let Some(raw_pem) = req
        .ssh_private_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if req.save_ssh_key_to_vault {
            let label = req
                .ssh_key_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("{} SSH Key", req.name.trim()));
            match crate::secrets::save_host_broker_ssh_key_to_vault(
                &state,
                vault_dest,
                &label,
                &target,
                Some(&id),
                raw_pem,
                vault_target_opt,
            )
            .await
            {
                Ok(saved) => {
                    ssh_auth.linked_secret_id = Some(saved.id);
                    if let Some(ref ext_ref) = saved.external_ref {
                        steps.push(format!(
                            "Saved SSH key '{}' to {:?} ({ext_ref}) & linked for host brokering",
                            saved.name, saved.source
                        ));
                    } else {
                        steps.push(format!(
                            "Linked & saved SSH key '{}' to Host-Brokered Local Vault",
                            saved.name
                        ));
                    }
                }
                Err(e) => {
                    steps.push(format!("Warning: could not save SSH key to {:?} ({e})", vault_dest));
                }
            }
        }
        match crate::secrets::write_ephemeral_ssh_key(&state, raw_pem) {
            Ok(path) => {
                ssh_auth.effective_key_path = Some(path.to_string_lossy().into_owned());
                ssh_auth.ephemeral_key_file = Some(path);
                if let Some(pass) = ssh_passphrase {
                    if let Ok(askpass) = crate::secrets::write_ephemeral_ssh_askpass(&state) {
                        ssh_auth.askpass_script = Some(askpass);
                        ssh_auth.askpass_secret = Some(pass);
                    }
                }
                steps.push("Using linked inline SSH private key".into());
            }
            Err(e) => {
                setup_error_msg = Some(e.clone());
                steps.push(format!("Failed to write ephemeral SSH key: {e}"));
            }
        }
    } else if let Some(ext_ref) = req
        .ssh_external_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match crate::secrets::resolve_external_ref_for_state(Some(&state), ext_ref).await {
            Ok(raw_key) => match crate::secrets::write_ephemeral_ssh_key(&state, &raw_key) {
                Ok(path) => {
                    ssh_auth.effective_key_path = Some(path.to_string_lossy().into_owned());
                    ssh_auth.ephemeral_key_file = Some(path);
                    if let Some(pass) = ssh_passphrase {
                        if let Ok(askpass) = crate::secrets::write_ephemeral_ssh_askpass(&state) {
                            ssh_auth.askpass_script = Some(askpass);
                            ssh_auth.askpass_secret = Some(pass);
                        }
                    }
                    steps.push(format!("Resolved external vault SSH key '{ext_ref}'"));
                }
                Err(e) => {
                    setup_error_msg = Some(e.clone());
                    steps.push(format!("Failed to write ephemeral SSH key: {e}"));
                }
            },
            Err(e) => {
                let msg = format!("Failed to resolve external SSH key '{ext_ref}': {e}");
                setup_error_msg = Some(msg.clone());
                steps.push(msg);
            }
        }
    } else if let Some(secret_id) = ssh_auth.linked_secret_id.clone() {
        match crate::secrets::resolve_ssh_key_for_target(&state, None, &target, Some(&secret_id))
            .await
        {
            Some((key_name, raw_key)) => {
                match crate::secrets::write_ephemeral_ssh_key(&state, &raw_key) {
                    Ok(path) => {
                        ssh_auth.effective_key_path = Some(path.to_string_lossy().into_owned());
                        ssh_auth.ephemeral_key_file = Some(path);
                        if let Some(pass) = ssh_passphrase {
                            if let Ok(askpass) = crate::secrets::write_ephemeral_ssh_askpass(&state) {
                                ssh_auth.askpass_script = Some(askpass);
                                ssh_auth.askpass_secret = Some(pass);
                            }
                        }
                        steps.push(format!("Using linked Vault SSH key '{key_name}'"));
                    }
                    Err(e) => {
                        setup_error_msg = Some(e.clone());
                        steps.push(format!("Failed to write ephemeral SSH key: {e}"));
                    }
                }
            }
            None => {
                let msg = format!("Linked Vault SSH key '{secret_id}' could not be resolved.");
                setup_error_msg = Some(msg.clone());
                steps.push(msg);
            }
        }
    } else if let Some(k) = req
        .ssh_key_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let expanded = expand_tilde_path(k);
        // On WSL2 /mnt/* mounts, local SSH key files may have 0777 perms which OpenSSH rejects;
        // mirror any overly permissive key into our native POSIX 0600 `/tmp` ephemeral keyfile.
        let mut needs_ephemeral_copy = false;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&expanded) {
                if (meta.permissions().mode() & 0o077) != 0 {
                    needs_ephemeral_copy = true;
                }
            }
        }
        if needs_ephemeral_copy {
            if let Ok(raw_key) = std::fs::read_to_string(&expanded) {
                match crate::secrets::write_ephemeral_ssh_key(&state, &raw_key) {
                    Ok(path) => {
                        ssh_auth.effective_key_path = Some(path.to_string_lossy().into_owned());
                        ssh_auth.ephemeral_key_file = Some(path);
                    }
                    Err(e) => {
                        setup_error_msg = Some(e.clone());
                        steps.push(format!("Failed to mirror SSH key permissions: {e}"));
                    }
                }
            } else {
                ssh_auth.effective_key_path = Some(expanded.clone());
            }
        } else {
            ssh_auth.effective_key_path = Some(expanded.clone());
        }
        if let Some(pass) = ssh_passphrase {
            if let Ok(askpass) = crate::secrets::write_ephemeral_ssh_askpass(&state) {
                ssh_auth.askpass_script = Some(askpass);
                ssh_auth.askpass_secret = Some(pass);
            }
        }
        steps.push(format!("Using local SSH key '{expanded}'"));
    } else if let Some((key_name, raw_key)) =
        crate::secrets::resolve_ssh_key_for_target(&state, None, &target, None).await
    {
        if let Ok(path) = crate::secrets::write_ephemeral_ssh_key(&state, &raw_key) {
            steps.push(format!("Using Host-Brokered Vault SSH key '{key_name}'"));
            ssh_auth.effective_key_path = Some(path.to_string_lossy().into_owned());
            ssh_auth.ephemeral_key_file = Some(path);
        }
    }

    if setup_error_msg.is_none() {
        let remote_cmd = "mkdir -p ~/.local/bin ~/.config/metrodeck-infra && uname -sm && (command -v metrodeck-infra >/dev/null 2>&1 && echo METRODECK_INFRA_PRESENT || echo METRODECK_INFRA_NEEDS_INSTALL)";
        let mut ssh = Command::new("ssh");
        ssh_auth.apply_common(&mut ssh, "-p", req.ssh_port);
        ssh.arg("--").arg(&target).arg(remote_cmd);

        match ssh.output().await {
            Ok(out) if out.status.success() => {
                ssh_ok = true;
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                steps.push(format!("SSH reachable ({stdout})"));

                // If authenticated by password and operator opted in, install a dedicated MetroDeck
                // Ed25519 key in remote `~/.ssh/authorized_keys` and save it to the isolated Vault.
                if ssh_auth.password_mode && req.bootstrap_ssh_key {
                    match bootstrap_remote_ssh_key(
                        &state,
                        &ssh_auth,
                        &id,
                        &req.name,
                        &target,
                        req.ssh_port,
                        vault_dest,
                        vault_target_opt,
                    )
                    .await
                    {
                        Ok((sec_id, sec_name, ext_ref)) => {
                            ssh_auth.linked_secret_id = Some(sec_id);
                            if let Some(eref) = ext_ref {
                                steps.push(format!(
                                    "Bootstrapped & saved SSH key '{sec_name}' to {:?} ({eref}) — future connects are passwordless",
                                    vault_dest
                                ));
                            } else {
                                steps.push(format!(
                                    "Bootstrapped & linked Vault SSH key '{sec_name}' on remote host (future connects are passwordless)"
                                ));
                            }
                        }
                        Err(e) => {
                            steps.push(format!("Skipped automatic SSH key bootstrap: {e}"));
                        }
                    }
                }

                // If a local compiled `metrodeck-infra` binary exists alongside this repo, push it directly!
                if let Some(local_bin) = find_local_ae_infra_binary() {
                    let mut scp = Command::new("scp");
                    ssh_auth.apply_common(&mut scp, "-P", req.ssh_port);
                    scp.arg(&local_bin)
                        .arg(format!("{target}:~/.local/bin/metrodeck-infra"));
                    if let Ok(scp_out) = scp.output().await {
                        if scp_out.status.success() {
                            steps.push("Uploaded metrodeck-infra binary via SCP".into());
                        }
                    }
                }

                // Launch/ensure ae-infra in background on target host (with unified OIDC + optional firewall port opening).
                // Security (OPS-04): Deliver any pairing token via a `0600` env file over SSH stdin
                // instead of `--pairing-token <tok>` on local/remote CLI argv.
                if let Some(tok) = pairing_token.as_deref() {
                    let quoted_tok = shell_single_quote(tok).map_err(|e| {
                        (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e })))
                    })?;
                    let env_payload = format!(
                        "AE_PAIRING_TOKEN={quoted_tok}\nMETRODECK_PAIRING_TOKEN={quoted_tok}\n"
                    );
                    let mut env_ssh = Command::new("ssh");
                    ssh_auth.apply_common(&mut env_ssh, "-p", req.ssh_port);
                    env_ssh
                        .arg("--")
                        .arg(&target)
                        .arg("umask 077 && mkdir -p ~/.local/state/metrodeck && chmod 700 ~/.local/state/metrodeck && cat > ~/.local/state/metrodeck/ae-infra.env && chmod 600 ~/.local/state/metrodeck/ae-infra.env")
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped());
                    if let Ok(mut child) = env_ssh.spawn() {
                        if let Some(mut stdin) = child.stdin.take() {
                            use tokio::io::AsyncWriteExt;
                            let _ = stdin.write_all(env_payload.as_bytes()).await;
                            let _ = stdin.shutdown().await;
                        }
                        let _ = child.wait_with_output().await;
                    }
                }
                let fw_cmd = if open_port {
                    format!(
                        "(sudo -n ufw allow {p}/tcp >/dev/null 2>&1 || sudo -n firewall-cmd --permanent --add-port={p}/tcp >/dev/null 2>&1 || true); ",
                        p = req.infra_port
                    )
                } else {
                    String::new()
                };
                let env_source_cmd = if pairing_token.is_some() {
                    "set -a; [ -f ~/.local/state/metrodeck/ae-infra.env ] && . ~/.local/state/metrodeck/ae-infra.env; set +a; "
                } else {
                    ""
                };
                let start_cmd = format!(
                    "{fw_cmd}mkdir -p ~/.local/state/metrodeck && chmod 700 ~/.local/state/metrodeck; chmod +x ~/.local/bin/ae-infra 2>/dev/null || true; {env_source_cmd}nohup ~/.local/bin/ae-infra --bind 0.0.0.0:{} --mode {mode_str} --auth {auth_str}{oidc_cli_args}{pub_cli_arg} >>~/.local/state/metrodeck/ae-infra.log 2>&1 & sleep 1",
                    req.infra_port
                );
                let mut start_ssh = Command::new("ssh");
                ssh_auth.apply_common(&mut start_ssh, "-p", req.ssh_port);
                start_ssh.arg("--").arg(&target).arg(&start_cmd);
                if let Ok(so) = start_ssh.output().await {
                    if so.status.success() {
                        steps.push(format!("Started ae-infra on :{port} ({mode_str}, auth={auth_str})", port = req.infra_port));
                    }
                }

                // Auto-provision a per-infra rotating secret lease (`~/.config/metrodeck/hub-lease.json`, 0600)
                // via SSH stdin (never visible in remote argv/ps) so this machine automatically rotates
                // short-lived tokens and brokers secrets from this control plane without static vault keys.
                match provision_remote_rotating_lease(
                    &state,
                    &ssh_auth,
                    &id,
                    req.name.trim(),
                    &target,
                    req.ssh_port,
                )
                .await
                {
                    Ok((fam_id, hub_url)) => {
                        provisioned_lease_family_id = Some(fam_id.clone());
                        steps.push(format!(
                            "Provisioned per-infra rotating lease ({fam_id}) pointing to {hub_url} (auto-rotates with reuse-detection)"
                        ));
                    }
                    Err(e) => {
                        steps.push(format!("Skipped automatic rotating lease provisioning: {e}"));
                    }
                }
            }
            Ok(out) => {
                let err_detail = format!(
                    "SSH command returned {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                setup_error_msg = Some(err_detail.clone());
                steps.push(err_detail);
            }
            Err(e) => {
                let err_detail = format!("SSH unavailable on host: {e}");
                setup_error_msg = Some(err_detail.clone());
                steps.push(err_detail);
            }
        }
    }
    let mut ts_setup_result: Option<SetupTailscaleResponse> = None;
    if ssh_ok && use_tailscale && req.tailscale_auto_install {
        let ts_req = SetupTailscaleRequest {
            advertise_lan_subnet: req.tailscale_advertise_subnet,
            custom_routes: None,
            auth_key: req.tailscale_auth_key.clone(),
            sudo_password: req
                .sudo_password
                .clone()
                .or_else(|| {
                    if ssh_auth.password_mode {
                        ssh_auth.askpass_secret.clone()
                    } else {
                        None
                    }
                }),
            ssh_password: None,
            enable_ssh: false,
            install_windows_client: false,
        };
        let ts_res = run_remote_tailscale_setup(&ssh_auth, &target, req.ssh_port, &ts_req).await;
        if let Some(ref dns) = ts_res.dns_name {
            steps.push(format!("Tailscale active: {dns} ({})", ts_res.ip.as_deref().unwrap_or("")));
        } else if let Some(ref url) = ts_res.auth_url {
            steps.push(format!("Tailscale installed — authorize at: {url}"));
        } else if ts_res.needs_sudo_password {
            steps.push("Tailscale install requires a sudo password — use 1-Click Tailscale Setup in the Infra drawer.".into());
        } else if !ts_res.output.trim().is_empty() {
            steps.push(format!("Tailscale setup: {}", ts_res.output.lines().last().unwrap_or("")));
        }
        ts_setup_result = Some(ts_res);
    }

    let mut nb_setup_result: Option<SetupNetbirdResponse> = None;
    if ssh_ok && use_netbird && req.netbird_auto_install {
        let nb_req = SetupNetbirdRequest {
            setup_key: req.netbird_setup_key.clone(),
            management_url: req.netbird_management_url.clone(),
            sudo_password: req
                .sudo_password
                .clone()
                .or_else(|| {
                    if ssh_auth.password_mode {
                        ssh_auth.askpass_secret.clone()
                    } else {
                        None
                    }
                }),
            ssh_password: None,
            install_windows_client: false,
        };
        let nb_res = run_remote_netbird_setup(&ssh_auth, &target, req.ssh_port, &nb_req).await;
        if let Some(ref fqdn) = nb_res.fqdn {
            steps.push(format!("NetBird active: {fqdn} ({})", nb_res.ip.as_deref().unwrap_or("")));
        } else if let Some(ref ip) = nb_res.ip {
            steps.push(format!("NetBird active: {ip}"));
        } else if let Some(ref url) = nb_res.auth_url {
            steps.push(format!("NetBird installed — authorize at: {url}"));
        } else if nb_res.needs_sudo_password {
            steps.push("NetBird install requires a sudo password — use 1-Click NetBird Setup in the Station drawer.".into());
        } else if !nb_res.output.trim().is_empty() {
            steps.push(format!("NetBird setup: {}", nb_res.output.lines().last().unwrap_or("")));
        }
        nb_setup_result = Some(nb_res);
    }

    let linked_secret_id_for_meta = ssh_auth.linked_secret_id.clone();
    drop(ssh_auth);

    let probed = if setup_error_msg.is_none() || ssh_ok {
        fetch_remote_infra_info(&endpoint, pairing_token.as_deref()).await
    } else {
        Err(setup_error_msg.clone().unwrap_or_else(|| "SSH setup failed".into()))
    };
    let now = Utc::now();
    let (health, final_setup_state, final_setup_error) = if probed.is_ok() {
        steps.push("Verified /infra/v1/info online!".into());
        (HealthState::Healthy, InfraSetupState::Ready, None)
    } else if ssh_ok {
        (HealthState::Warning, InfraSetupState::Ready, None)
    } else {
        let err_str = setup_error_msg
            .or_else(|| probed.as_ref().err().cloned())
            .unwrap_or_else(|| "SSH installation failed".into());
        (HealthState::Offline, InfraSetupState::Failed, Some(err_str))
    };

    let conn_flags = format!(
        "{}{}{}",
        if use_tailscale { " --tailscale" } else { "" },
        if use_netbird { " --netbird" } else { "" },
        if open_port { " --open-port" } else { "" },
    );
    let manual_install_cmd = format!(
        "curl -fsSL https://raw.githubusercontent.com/AlwaysOverScope/metrodeck-infra/main/scripts/install.sh | sudo bash -s -- --mode {mode_str} --auth {auth_str} --bind 0.0.0.0:{}{}{}{}{}",
        req.infra_port,
        pairing_token
            .as_deref()
            .map(|t| format!(" --pairing-token {t}"))
            .unwrap_or_default(),
        oidc_cli_args,
        pub_cli_arg,
        conn_flags,
    );

    let mut metadata = initial_metadata;
    metadata.insert("ssh_target".into(), target.clone());
    metadata.insert("ssh_port".into(), req.ssh_port.to_string());
    if let Some(ref sid) = linked_secret_id_for_meta {
        metadata.insert("ssh_secret_id".into(), sid.clone());
    }
    if let Some(ref fid) = provisioned_lease_family_id {
        metadata.insert("hub_lease_family_id".into(), fid.clone());
    }

    let priority_for = |kind_key: &str, default_prio: u8| -> u8 {
        if preferred_conn == kind_key {
            5
        } else {
            default_prio
        }
    };

    let mut endpoints: Vec<InfraEndpointCandidate> = probed
        .as_ref()
        .ok()
        .and_then(|v| v.get("endpoints").and_then(|e| serde_json::from_value(e.clone()).ok()))
        .unwrap_or_default();

    // Re-score probed endpoints so the operator's preferred connectivity method always wins!
    for ep in &mut endpoints {
        match ep.kind {
            InfraEndpointKind::Tailscale if preferred_conn == "tailscale" => ep.priority = 5,
            InfraEndpointKind::Netbird if preferred_conn == "netbird" => ep.priority = 5,
            InfraEndpointKind::Lan if preferred_conn == "lan" => ep.priority = 5,
            InfraEndpointKind::Public if preferred_conn == "public_port" => ep.priority = 5,
            _ => {}
        }
    }

    if let Some(ts_u) = req
        .tailscale_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !endpoints.iter().any(|e| e.url == ts_u) {
            endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: ts_u.to_string(),
                priority: priority_for("tailscale", 10),
            });
        }
    }
    if let Some(nb_u) = req
        .netbird_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !endpoints.iter().any(|e| e.url == nb_u) {
            endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url: nb_u.to_string(),
                priority: priority_for("netbird", 10),
            });
        }
    }
    if use_lan {
        let lan_u = req
            .lan_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| endpoint.clone());
        if !endpoints.iter().any(|e| e.url == lan_u) {
            endpoints.push(InfraEndpointCandidate {
                kind: if lan_u.contains(".netbird.")
                    || (use_netbird && !use_tailscale && lan_u.contains("://100."))
                {
                    InfraEndpointKind::Netbird
                } else if lan_u.contains(".ts.net") || lan_u.contains("://100.") {
                    InfraEndpointKind::Tailscale
                } else {
                    InfraEndpointKind::Lan
                },
                url: lan_u,
                priority: priority_for("lan", 15),
            });
        }
    } else if !endpoints.iter().any(|e| e.url == endpoint) {
        endpoints.push(InfraEndpointCandidate {
            kind: if use_netbird
                && (endpoint.contains(".netbird.") || (!use_tailscale && endpoint.contains("://100.")))
            {
                InfraEndpointKind::Netbird
            } else if use_tailscale && (endpoint.contains(".ts.net") || endpoint.contains("://100.")) {
                InfraEndpointKind::Tailscale
            } else {
                InfraEndpointKind::Lan
            },
            url: endpoint.clone(),
            priority: priority_for(
                if use_netbird && !use_tailscale {
                    "netbird"
                } else if use_tailscale {
                    "tailscale"
                } else {
                    "lan"
                },
                10,
            ),
        });
    }
    if let Some(pub_u) = req.public_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !endpoints.iter().any(|e| e.url == pub_u) {
            endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Public,
                url: pub_u.to_string(),
                priority: priority_for("public_port", 30),
            });
        }
    }
    let ts_auth_url = ts_setup_result.as_ref().and_then(|r| r.auth_url.clone());
    let ts_advertised_subnet = ts_setup_result
        .as_ref()
        .and_then(|r| r.advertised_subnet.clone());
    let ts_needs_sudo = ts_setup_result
        .as_ref()
        .map(|r| r.needs_sudo_password)
        .unwrap_or(false);
    let nb_auth_url = nb_setup_result.as_ref().and_then(|r| r.auth_url.clone());
    let nb_needs_sudo = nb_setup_result
        .as_ref()
        .map(|r| r.needs_sudo_password)
        .unwrap_or(false);

    if let Some(ref ts_res) = ts_setup_result {
        if let Some(ref dns) = ts_res.dns_name {
            let url = format!("http://{dns}:{}", req.infra_port);
            if !endpoints.iter().any(|e| e.url == url) {
                endpoints.push(InfraEndpointCandidate {
                    kind: InfraEndpointKind::Tailscale,
                    url,
                    priority: priority_for("tailscale", 20),
                });
            }
        }
        if let Some(ref ip) = ts_res.ip {
            let url = format!("http://{ip}:{}", req.infra_port);
            if !endpoints.iter().any(|e| e.url == url) {
                endpoints.push(InfraEndpointCandidate {
                    kind: InfraEndpointKind::Tailscale,
                    url,
                    priority: priority_for("tailscale", 22),
                });
            }
        }
    }
    if let Some(ref nb_res) = nb_setup_result {
        if let Some(ref fqdn) = nb_res.fqdn {
            let url = format!("http://{fqdn}:{}", req.infra_port);
            if !endpoints.iter().any(|e| e.url == url) {
                endpoints.push(InfraEndpointCandidate {
                    kind: InfraEndpointKind::Netbird,
                    url,
                    priority: priority_for("netbird", 20),
                });
            }
        }
        if let Some(ref ip) = nb_res.ip {
            let url = format!("http://{ip}:{}", req.infra_port);
            if !endpoints.iter().any(|e| e.url == url) {
                endpoints.push(InfraEndpointCandidate {
                    kind: InfraEndpointKind::Netbird,
                    url,
                    priority: priority_for("netbird", 22),
                });
            }
        }
    }
    endpoints.sort_by_key(|e| e.priority);
    let primary_endpoint = endpoints
        .first()
        .map(|e| e.url.clone())
        .unwrap_or(endpoint);

    let spec = ManagedInfraSpec {
        id: id.clone(),
        name: req.name.trim().to_string(),
        mode: req.mode,
        endpoint: primary_endpoint,
        endpoints,
        connectivity: req.connectivity,
        auth_mode: effective_auth_mode,
        oidc: effective_oidc,
        allocation_mode: req.allocation_mode,
        drivers: existing_spec
            .as_ref()
            .map(|s| s.drivers.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| vec!["local".into()]),
        has_credentials: pairing_token.is_some(),
        health,
        version: probed
            .ok()
            .and_then(|v| v.get("version").and_then(|s| s.as_str()).map(String::from)),
        last_seen_at: if health == HealthState::Healthy {
            Some(now)
        } else {
            None
        },
        setup_state: Some(final_setup_state),
        setup_error: final_setup_error.clone(),
        setup_steps: steps.clone(),
        last_setup_at: Some(now),
        strict_mode: preserved_strict_mode,
        ssh_target: Some(target),
        ssh_port: Some(req.ssh_port),
        ssh_secret_id: linked_secret_id_for_meta.clone(),
        compute_policy: existing_spec
            .as_ref()
            .map(|s| s.compute_policy.clone())
            .unwrap_or_default(),
        tags: req.tags,
        metadata,
        created_at,
        updated_at: now,
    };

    let (saved, seq) = state
        .store
        .upsert_managed_infra(spec)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    let install_ok = final_setup_state == InfraSetupState::Ready;
    let _ = state.store.append_event(
        "infra.audit",
        Some(saved.id.clone()),
        None,
        json!({
            "action": if install_ok { "install_succeeded" } else { "install_failed" },
            "infra_id": saved.id,
            "name": saved.name,
            "endpoint": saved.endpoint,
            "ssh_target": saved.ssh_target,
            "health": saved.health,
            "setup_state": saved.setup_state,
            "setup_error": final_setup_error,
            "steps": steps,
        }),
    );
    crate::storage_sync::mark_storage_dirty(if install_ok {
        "infra_connect"
    } else {
        "infra_install_failed"
    });

    Ok(Json(json!({
        "ok": install_ok,
        "error": final_setup_error,
        "infra": saved,
        "steps": steps,
        "install_output": steps.join("\n"),
        "install_command": manual_install_cmd,
        "manual_install_command": manual_install_cmd,
        "pairing_token": pairing_token,
        "linked_ssh_secret_id": linked_secret_id_for_meta,
        "tailscale_auth_url": ts_auth_url,
        "tailscale_advertised_subnet": ts_advertised_subnet,
        "tailscale_needs_sudo_password": ts_needs_sudo,
        "netbird_auth_url": nb_auth_url,
        "netbird_needs_sudo_password": nb_needs_sudo,
        "seq": seq,
    })))
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PatchInfraRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub endpoints: Option<Vec<InfraEndpointCandidate>>,
    #[serde(default)]
    pub ssh_target: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub ssh_secret_id: Option<String>,
    #[serde(default)]
    pub connectivity: Option<InfraConnectivityMode>,
    #[serde(default)]
    pub auth_mode: Option<InfraAuthMode>,
    #[serde(default)]
    pub strict_mode: Option<bool>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

/// `PATCH /api/v1/infras/{id}` — Edit a saved Managed Station's connection, SSH, or strict-mode settings.
pub async fn api_patch_infra(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(patch): Json<PatchInfraRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut spec = state.store.get_managed_infra(&id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{id}' not found") })),
        )
    })?;

    let mut changed: Vec<&'static str> = Vec::new();
    let old_endpoint = spec.endpoint.clone();
    let old_endpoints = spec.endpoints.clone();
    let mut endpoint_origin_moved = false;
    if let Some(name) = patch.name {
        let trimmed = name.trim().to_string();
        if !trimmed.is_empty() && trimmed != spec.name {
            spec.name = trimmed;
            changed.push("name");
        }
    }
    if let Some(ep) = patch.endpoint {
        let trimmed = ep.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() && trimmed != spec.endpoint {
            crate::extensions::validate_outbound_http_url(&trimmed, &[]).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("invalid endpoint: {e}") })),
                )
            })?;
            if crate::net_security::endpoint_origin_changed(Some(&old_endpoint), Some(&trimmed)) {
                endpoint_origin_moved = true;
            }
            spec.endpoint = trimmed;
            changed.push("endpoint");
        }
    }
    if let Some(endpoints) = patch.endpoints {
        for cand in &endpoints {
            let trimmed = cand.url.trim();
            if !trimmed.is_empty() {
                crate::extensions::validate_outbound_http_url(trimmed, &[]).map_err(|e| {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "ok": false, "error": format!("invalid endpoint candidate: {e}") })),
                    )
                })?;
                let had_origin = old_endpoints.iter().any(|o| {
                    !crate::net_security::endpoint_origin_changed(Some(&o.url), Some(trimmed))
                }) || !crate::net_security::endpoint_origin_changed(
                    Some(&old_endpoint),
                    Some(trimmed),
                );
                if !had_origin {
                    endpoint_origin_moved = true;
                }
            }
        }
        spec.endpoints = endpoints;
        changed.push("endpoints");
    }
    // Security (SRV-R3-H1): Clear stored infra token whenever any endpoint origin changes
    // so an attacker cannot redirect a saved infra to capture its pairing token.
    if endpoint_origin_moved {
        delete_infra_token(&state, &spec.id);
        clear_resolved_infra_endpoint(&spec.id);
        spec.has_credentials = false;
        changed.push("credentials_cleared");
    } else if changed.contains(&"endpoint") || changed.contains(&"endpoints") {
        clear_resolved_infra_endpoint(&spec.id);
    }
    if let Some(ssh_target) = patch.ssh_target {
        let trimmed = ssh_target.trim().to_string();
        if trimmed.is_empty() {
            spec.ssh_target = None;
            spec.metadata.remove("ssh_target");
        } else {
            spec.ssh_target = Some(trimmed.clone());
            spec.metadata.insert("ssh_target".into(), trimmed);
        }
        changed.push("ssh_target");
    }
    if let Some(ssh_port) = patch.ssh_port {
        spec.ssh_port = Some(ssh_port);
        spec.metadata
            .insert("ssh_port".into(), ssh_port.to_string());
        changed.push("ssh_port");
    }
    if let Some(ssh_secret_id) = patch.ssh_secret_id {
        let trimmed = ssh_secret_id.trim().to_string();
        if trimmed.is_empty() {
            spec.ssh_secret_id = None;
            spec.metadata.remove("ssh_secret_id");
        } else {
            spec.ssh_secret_id = Some(trimmed.clone());
            spec.metadata.insert("ssh_secret_id".into(), trimmed);
        }
        changed.push("ssh_secret_id");
    }
    if let Some(connectivity) = patch.connectivity {
        spec.connectivity = connectivity;
        changed.push("connectivity");
    }
    if let Some(auth_mode) = patch.auth_mode {
        spec.auth_mode = auth_mode;
        changed.push("auth_mode");
    }
    if let Some(strict_mode) = patch.strict_mode {
        spec.strict_mode = strict_mode;
        changed.push("strict_mode");
    }
    if let Some(tags) = patch.tags {
        spec.tags = tags;
        changed.push("tags");
    }
    spec.updated_at = Utc::now();

    let (saved, seq) = state
        .store
        .upsert_managed_infra(spec)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;

    let _ = state.store.append_event(
        "infra.audit",
        Some(saved.id.clone()),
        None,
        json!({
            "action": "updated",
            "infra_id": saved.id,
            "name": saved.name,
            "changed_fields": changed,
            "strict_mode": saved.strict_mode,
            "ssh_target": saved.ssh_target,
            "ssh_secret_id": saved.ssh_secret_id,
        }),
    );
    crate::storage_sync::mark_storage_dirty("infra_patch");

    Ok(Json(json!({
        "ok": true,
        "infra": saved,
        "changed_fields": changed,
        "seq": seq,
    })))
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RetryInfraInstallRequest {
    #[serde(default)]
    pub ssh_target: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub ssh_secret_id: Option<String>,
    #[serde(default)]
    pub ssh_auth_mode: Option<String>,
    #[serde(default)]
    pub ssh_key_path: Option<String>,
    #[serde(default)]
    pub ssh_private_key: Option<String>,
    #[serde(default)]
    pub ssh_key_passphrase: Option<String>,
    #[serde(default)]
    pub ssh_password: Option<String>,
    #[serde(default)]
    pub sudo_password: Option<String>,
    #[serde(default)]
    pub save_ssh_key_to_vault: bool,
    #[serde(default)]
    pub bootstrap_ssh_key: bool,
    #[serde(default)]
    pub tailscale_auth_key: Option<String>,
    #[serde(default)]
    pub tailscale_auto_install: Option<bool>,
    #[serde(default)]
    pub netbird_setup_key: Option<String>,
    #[serde(default)]
    pub netbird_management_url: Option<String>,
    #[serde(default)]
    pub netbird_auto_install: Option<bool>,
}

/// `POST /api/v1/infras/{id}/retry-install` — Retry SSH installation in place for a saved Managed Station.
pub async fn api_retry_infra_install(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<RetryInfraInstallRequest>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let spec = state.store.get_managed_infra(&id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{id}' not found") })),
        )
    })?;
    let opts = body.map(|Json(b)| b).unwrap_or_default();

    let ssh_target = opts
        .ssh_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| spec.ssh_target.clone().filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            spec.metadata
                .get("ssh_target")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "Station has no saved ssh_target. Edit the station to set user@host first."
                })),
            )
        })?;

    let ssh_port = opts
        .ssh_port
        .or(spec.ssh_port)
        .or_else(|| {
            spec.metadata
                .get("ssh_port")
                .and_then(|s| s.parse::<u16>().ok())
        })
        .unwrap_or(22);

    let ssh_secret_id = opts
        .ssh_secret_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| spec.ssh_secret_id.clone().filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            spec.metadata
                .get("ssh_secret_id")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let infra_port = spec
        .endpoint
        .rsplit(':')
        .next()
        .and_then(|p| p.split('/').next())
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8430);

    let enable_tailscale = spec.connectivity == InfraConnectivityMode::Tailscale
        || spec
            .metadata
            .get("tailscale")
            .map(|s| s == "true")
            .unwrap_or(false);
    let enable_netbird = spec.connectivity == InfraConnectivityMode::Netbird
        || spec
            .metadata
            .get("netbird")
            .map(|s| s == "true")
            .unwrap_or(false);
    let open_firewall_port = spec.connectivity == InfraConnectivityMode::PublicPort
        || spec
            .metadata
            .get("open_firewall_port")
            .map(|s| s == "true")
            .unwrap_or(false);
    let connectivity_methods = spec
        .metadata
        .get("connectivity_methods")
        .map(|s| {
            s.split(',')
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let req = InstallInfraSshRequest {
        name: spec.name.clone(),
        ssh_target,
        ssh_port,
        ssh_auth_mode: opts.ssh_auth_mode,
        ssh_secret_id,
        ssh_key_path: opts.ssh_key_path,
        ssh_private_key: opts.ssh_private_key,
        ssh_key_name: None,
        ssh_key_passphrase: opts.ssh_key_passphrase,
        ssh_password: opts.ssh_password,
        save_ssh_key_to_vault: opts.save_ssh_key_to_vault,
        ssh_key_vault_source: None,
        ssh_key_vault_target: None,
        ssh_external_ref: None,
        bootstrap_ssh_key: opts.bootstrap_ssh_key,
        mode: spec.mode,
        auth_mode: spec.auth_mode,
        use_account_oidc: spec.auth_mode == InfraAuthMode::Oidc,
        oidc: spec.oidc.clone(),
        infra_port,
        connectivity: spec.connectivity,
        connectivity_methods,
        preferred_connectivity: spec.metadata.get("preferred_connectivity").cloned(),
        tailscale_endpoint: spec
            .endpoints
            .iter()
            .find(|e| e.kind == InfraEndpointKind::Tailscale)
            .map(|e| e.url.clone()),
        netbird_endpoint: spec
            .endpoints
            .iter()
            .find(|e| e.kind == InfraEndpointKind::Netbird)
            .map(|e| e.url.clone()),
        lan_endpoint: spec
            .endpoints
            .iter()
            .find(|e| e.kind == InfraEndpointKind::Lan)
            .map(|e| e.url.clone()),
        enable_tailscale,
        tailscale_auto_install: opts.tailscale_auto_install.unwrap_or(false),
        tailscale_advertise_subnet: false,
        tailscale_auth_key: opts.tailscale_auth_key,
        enable_netbird,
        netbird_auto_install: opts.netbird_auto_install.unwrap_or(false),
        netbird_setup_key: opts.netbird_setup_key,
        netbird_management_url: opts.netbird_management_url,
        sudo_password: opts.sudo_password,
        open_firewall_port,
        public_url: spec
            .endpoints
            .iter()
            .find(|e| e.kind == InfraEndpointKind::Public)
            .map(|e| e.url.clone()),
        allocation_mode: spec.allocation_mode,
        enable_ups: spec
            .metadata
            .get("ups_enabled")
            .map(|s| s == "true")
            .unwrap_or(false),
        tags: spec.tags.clone(),
    };

    run_install_infra_ssh(state, req, Some(id)).await
}

/// `GET /api/v1/infras/{id}/audit` — Return recent audit events recorded for a Managed Station.
pub async fn api_infra_audit(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let events = state
        .store
        .list_events_for_entity(&id, 100)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;
    let entries: Vec<Value> = events
        .into_iter()
        .map(|ev| {
            json!({
                "seq": ev.seq,
                "event_type": ev.event_type,
                "entity_id": ev.entity_id,
                "project_id": ev.project_id,
                "payload": ev.payload,
                "created_at": ev.created_at,
            })
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "infra_id": id,
        "count": entries.len(),
        "entries": entries,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct StackTopologyQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub include_live_envs: Option<bool>,
}

/// Collect unified compute stack topology: local station telemetry, all Managed Stations with
/// CPU/RAM/disk snapshots, active agent counts, HostSpecs, and free/available VMs.
pub async fn collect_stack_topology(
    state: &AppState,
    project_id: Option<&str>,
    include_live_envs: bool,
) -> Value {
    let local_compute = collect_local_compute_telemetry();
    let local_cfg = get_local_infra_config(state);
    let local_endpoints = detect_local_endpoints_with_tls(
        &local_cfg.bind_addr,
        local_cfg.public_url.as_deref(),
        state_tls_enabled(state),
    );

    let sessions = state.store.list_agent_sessions().unwrap_or_default();
    let managed_infras = state.store.list_managed_infras().unwrap_or_default();
    let snapshots = state.store.list_infra_snapshots().unwrap_or_default();
    let hosts = state.store.list_hosts().unwrap_or_default();

    let active_sessions: Vec<_> = sessions
        .iter()
        .filter(|s| {
            !matches!(
                s.status,
                metrodeck_protocol::EntityStatus::Stopped | metrodeck_protocol::EntityStatus::Error
            )
        })
        .collect();

    let local_active_agents = active_sessions
        .iter()
        .filter(|s| s.infra_id.is_none() || s.infra_id.as_deref() == Some("local-pc"))
        .count();

    let active_env_ids: std::collections::HashSet<&str> = active_sessions
        .iter()
        .filter_map(|s| s.environment_id.as_deref())
        .collect();

    let mut stations: Vec<Value> = Vec::new();
    let mut free_vms: Vec<Value> = Vec::new();
    let mut online_stations = 1usize; // local station is always online

    let http_client =
        crate::net_security::build_lan_http_client(std::time::Duration::from_secs(3), false).ok();

    for infra in &managed_infras {
        if infra.id == "local-pc" {
            continue;
        }
        let snap = snapshots
            .iter()
            .find(|s| s.node_id == infra.id || s.name.eq_ignore_ascii_case(&infra.name));
        let station_agents: Vec<&metrodeck_protocol::AgentSessionSpec> = active_sessions
            .iter()
            .copied()
            .filter(|s| s.infra_id.as_deref() == Some(infra.id.as_str()))
            .collect();

        if matches!(infra.health, HealthState::Healthy | HealthState::Warning) {
            online_stations += 1;
        }

        let mut live_envs: Vec<Value> = Vec::new();
        let mut station_free_vms: Vec<Value> = Vec::new();
        if include_live_envs
            && matches!(infra.health, HealthState::Healthy | HealthState::Warning)
            && !infra.endpoint.trim().is_empty()
        {
            if let Some(ref base_client) = http_client {
                let active_base = get_resolved_infra_endpoint(&infra.id)
                    .unwrap_or_else(|| infra.endpoint.trim_end_matches('/').to_string());
                let url = format!("{}/infra/v1/environments", active_base.trim_end_matches('/'));
                if crate::extensions::validate_outbound_http_url(&url, &[]).is_ok() {
                    if let Ok((pinned_client, transport_verified)) =
                        resolve_verified_infra_client_and_mode(
                            infra,
                            &url,
                            std::time::Duration::from_secs(3),
                        )
                        .await
                    {
                        let client = pinned_client.as_ref().unwrap_or(base_client);
                        let mut req = client.get(&url);
                        if let Some(tok) = resolve_infra_auth_token_with_verified_transport(
                            state,
                            infra,
                            false,
                            transport_verified,
                        )
                        .await
                        {
                            req = req.bearer_auth(tok);
                        }
                        if let Ok(resp) = req.send().await {
                            if resp.status().is_success() {
                                if let Ok(raw) = crate::peer_federation::read_bounded_json::<Value>(
                                    resp,
                                    crate::peer_federation::MAX_PEER_LIST_JSON_BYTES,
                                )
                                .await
                                {
                                    let arr = raw
                                        .as_array()
                                        .cloned()
                                        .or_else(|| {
                                            raw.get("environments")
                                                .and_then(|v| v.as_array())
                                                .cloned()
                                        })
                                        .unwrap_or_default();
                                    for env_val in arr {
                                        let env_id = env_val
                                            .get("id")
                                            .or_else(|| env_val.get("environment_id"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let sessions_on_env = env_val
                                            .get("active_sessions")
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or_else(|| {
                                                if !env_id.is_empty()
                                                    && active_env_ids.contains(env_id.as_str())
                                                {
                                                    1
                                                } else {
                                                    0
                                                }
                                            });
                                        if sessions_on_env == 0 {
                                            let vm_entry = json!({
                                                "infra_id": infra.id,
                                                "infra_name": infra.name,
                                                "environment_id": env_id,
                                                "environment": env_val,
                                            });
                                            station_free_vms.push(vm_entry.clone());
                                            free_vms.push(vm_entry);
                                        }
                                        live_envs.push(env_val);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        stations.push(json!({
            "id": infra.id,
            "name": infra.name,
            "mode": infra.mode,
            "endpoint": infra.endpoint,
            "connectivity": infra.connectivity,
            "auth_mode": infra.auth_mode,
            "allocation_mode": infra.allocation_mode,
            "drivers": infra.drivers,
            "health": infra.health,
            "setup_state": infra.setup_state,
            "setup_error": infra.setup_error,
            "strict_mode": infra.strict_mode,
            "ssh_target": infra.ssh_target,
            "version": infra.version,
            "tags": infra.tags,
            "last_seen_at": infra.last_seen_at,
            "active_agents": station_agents.len(),
            "active_agent_ids": station_agents.iter().map(|s| s.entity_id.as_str()).collect::<Vec<_>>(),
            "compute": snap.and_then(|s| s.compute.as_ref()),
            "ups": snap.and_then(|s| s.ups.as_ref()),
            "observed_at": snap.map(|s| s.observed_at),
            "environments": live_envs,
            "free_vms": station_free_vms,
        }));
    }

    let host_entries: Vec<Value> = hosts
        .iter()
        .map(|h| {
            let host_agents = active_sessions
                .iter()
                .filter(|s| s.host_id == h.id)
                .count();
            json!({
                "id": h.id,
                "name": h.name,
                "provider": h.provider,
                "lockai_endpoint": h.lockai_endpoint,
                "active_agents": host_agents,
                "is_free": host_agents == 0,
            })
        })
        .collect();

    let project_bindings = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|pid| state.store.get_project(pid).ok())
        .map(|p| {
            json!({
                "project_id": p.id,
                "project_name": p.name,
                "default_infra_id": p.default_infra_id,
                "infra_bindings": p.infra_bindings,
            })
        });

    let local_station = json!({
        "id": "local-pc",
        "name": "Local Station (This Host)",
        "mode": ManagedInfraMode::LocalHosted,
        "hosted_infra_enabled": local_cfg.enabled,
        "connectivity": local_cfg.connectivity,
        "endpoints": local_endpoints,
        "drivers": ["local", "tmux"],
        "health": HealthState::Healthy,
        "active_agents": local_active_agents,
        "compute": local_compute,
    });

    json!({
        "ok": true,
        "generated_at": Utc::now(),
        "local_station": local_station,
        "stations": stations,
        "hosts": host_entries,
        "free_vms": free_vms,
        "project": project_bindings,
        "summary": {
            "total_stations": stations.len() + 1,
            "online_stations": online_stations,
            "total_hosts": host_entries.len(),
            "total_active_agents": active_sessions.len(),
            "free_vm_count": free_vms.len(),
        },
    })
}

/// `GET /api/v1/stack/topology` — Return unified compute topology across local host, Managed Stations, and free VMs.
pub async fn api_stack_topology(
    State(state): State<AppState>,
    Query(q): Query<StackTopologyQuery>,
) -> Json<Value> {
    let topology = collect_stack_topology(
        &state,
        q.project_id.as_deref(),
        q.include_live_envs.unwrap_or(true),
    )
    .await;
    Json(topology)
}

/// `POST /api/v1/infras/install/provider` — 1-Click Provider API Deploy (Proxmox / Docker / DO / Cloud VM).
pub async fn api_install_infra_provider(
    State(state): State<AppState>,
    Json(req): Json<InstallInfraProviderRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = req.provider.trim().to_lowercase();
    if provider.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "provider is required" })),
        ));
    }

    let effective_auth_mode = if req.use_account_oidc {
        InfraAuthMode::Oidc
    } else {
        req.auth_mode
    };
    let effective_oidc = if req.use_account_oidc || effective_auth_mode == InfraAuthMode::Oidc {
        req.oidc
            .clone()
            .or_else(|| resolve_account_oidc_settings(&state))
    } else {
        req.oidc.clone()
    };

    let id = metrodeck_protocol::unique_id(&req.name, "infra");
    if let Some(api_tok) = req.api_token.as_deref().filter(|s| !s.trim().is_empty()) {
        save_infra_token(&state, &id, api_tok)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))))?;
    }

    let pairing_token = if effective_auth_mode == InfraAuthMode::PairingToken {
        Some(generate_csprng_pairing_token().map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?)
    } else {
        None
    };

    let mode_str = match req.mode {
        ManagedInfraMode::ControlPlane => "control-plane",
        ManagedInfraMode::HostNode | ManagedInfraMode::LocalHosted => "host-node",
    };
    let auth_str = match effective_auth_mode {
        InfraAuthMode::Disabled => "disabled",
        InfraAuthMode::PairingToken => "pairing-token",
        InfraAuthMode::Oidc => "oidc",
    };
    let oidc_cli_args = format_oidc_cli_args(effective_oidc.as_ref())
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
    let use_tailscale = req.enable_tailscale || req.connectivity == InfraConnectivityMode::Tailscale;
    let use_netbird = req.enable_netbird || req.connectivity == InfraConnectivityMode::Netbird;
    let open_port = req.open_firewall_port || req.connectivity == InfraConnectivityMode::PublicPort;
    let pub_cli_arg = match req.public_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) => format!(
            " --public-url {}",
            shell_single_quote(u)
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?
        ),
        None => String::new(),
    };
    let conn_flags = format!(
        "{}{}{}",
        if use_tailscale { " --tailscale" } else { "" },
        if use_netbird { " --netbird" } else { "" },
        if open_port { " --open-port" } else { "" },
    );
    let ts_install_line = if use_tailscale {
        "  - curl -fsSL https://tailscale.com/install.sh | sh\n"
    } else {
        ""
    };
    let nb_install_line = if use_netbird {
        let mut up_cmd = String::from("netbird up");
        if let Some(murl) = req
            .netbird_management_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let quoted = shell_single_quote(murl)
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
            up_cmd.push_str(&format!(" --management-url {quoted}"));
        }
        if let Some(skey) = req
            .netbird_setup_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let quoted = shell_single_quote(skey)
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
            up_cmd.push_str(&format!(" --setup-key {quoted}"));
        }
        format!(
            "  - curl -fsSL https://pkgs.netbird.io/install.sh | sh\n  - {up_cmd}\n"
        )
    } else {
        String::new()
    };

    let cloud_init = format!(
        "#cloud-config\nruncmd:\n{ts_install_line}{nb_install_line}  - curl -fsSL https://raw.githubusercontent.com/AlwaysOverScope/metrodeck-infra/main/scripts/install.sh | sudo bash -s -- --mode {mode_str} --auth {auth_str}{}{}{}{}\n",
        pairing_token
            .as_deref()
            .map(|t| format!(" --pairing-token {t}"))
            .unwrap_or_default(),
        oidc_cli_args,
        pub_cli_arg,
        conn_flags,
    );

    let endpoint = req
        .public_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| req.endpoint.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| format!("https://{}.pending.metrodeck.local:8430", sanitize_id(&id)));

    let mut endpoints = vec![InfraEndpointCandidate {
        kind: if use_netbird && !use_tailscale {
            InfraEndpointKind::Netbird
        } else if use_tailscale {
            InfraEndpointKind::Tailscale
        } else if use_netbird {
            InfraEndpointKind::Netbird
        } else if open_port {
            InfraEndpointKind::Public
        } else {
            InfraEndpointKind::Lan
        },
        url: endpoint.clone(),
        priority: 20,
    }];
    if let Some(ep) = req.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !endpoints.iter().any(|e| e.url == ep) {
            endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: ep.to_string(),
                priority: 10,
            });
        }
    }

    let now = Utc::now();
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("provider".into(), provider.clone());
    metadata.insert("tailscale".into(), use_tailscale.to_string());
    metadata.insert("netbird".into(), use_netbird.to_string());
    metadata.insert("open_firewall_port".into(), open_port.to_string());
    if let Some(ref r) = req.region {
        metadata.insert("region".into(), r.clone());
    }
    if let Some(ref tpl) = req.template_or_image {
        metadata.insert("template".into(), tpl.clone());
    }

    let spec = ManagedInfraSpec {
        id: id.clone(),
        name: req.name.trim().to_string(),
        mode: req.mode,
        endpoint,
        endpoints,
        connectivity: req.connectivity,
        auth_mode: effective_auth_mode,
        oidc: effective_oidc,
        allocation_mode: req.allocation_mode,
        drivers: vec![provider],
        has_credentials: req.api_token.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false),
        health: HealthState::Unknown,
        version: None,
        last_seen_at: None,
        setup_state: Some(InfraSetupState::Installing),
        setup_error: None,
        setup_steps: vec!["Generated cloud-init bootstrap manifest".into()],
        last_setup_at: Some(now),
        strict_mode: false,
        ssh_target: None,
        ssh_port: None,
        ssh_secret_id: None,
        compute_policy: Default::default(),
        tags: req.tags,
        metadata,
        created_at: now,
        updated_at: now,
    };

    let (saved, seq) = state
        .store
        .upsert_managed_infra(spec)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    crate::storage_sync::mark_storage_dirty("infra_connect");

    Ok(Json(json!({
        "ok": true,
        "infra": saved,
        "cloud_init": cloud_init,
        "pairing_token": pairing_token,
        "seq": seq,
    })))
}

/// `POST /api/v1/infras/{id}/power/{action}` — Proxy power action to a remote `ae-infra`.
pub async fn api_infra_power_action(
    State(state): State<AppState>,
    AxumPath((id, action)): AxumPath<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let clean_action = action.trim().to_ascii_lowercase();
    const ALLOWED_POWER_ACTIONS: &[&str] = &[
        "reboot",
        "shutdown",
        "poweroff",
        "suspend",
        "hibernate",
        "wake",
        "wol",
    ];
    if !ALLOWED_POWER_ACTIONS.contains(&clean_action.as_str()) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("unsupported power action '{action}'")
            })),
        ));
    }
    let spec = state
        .store
        .get_managed_infra(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let resolved_base = resolve_active_infra_base_url(&state, &spec).await;
    let base = resolved_base.trim_end_matches('/');
    let url = format!("{base}/infra/v1/power/{clean_action}");
    crate::extensions::validate_outbound_http_url(&url, &[])
        .map_err(|e| (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e }))))?;
    let (pinned_client, transport_verified) = resolve_verified_infra_client_and_mode(
        &spec,
        &url,
        std::time::Duration::from_secs(10),
    )
    .await
    .map_err(|e| (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e }))))?;
    let client = match pinned_client {
        Some(c) => c,
        None => crate::net_security::build_lan_http_client(std::time::Duration::from_secs(10), false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))))?,
    };
    let token =
        resolve_infra_auth_token_with_verified_transport(&state, &spec, false, transport_verified)
            .await;
    let mut req = client.post(&url);
    if let Some(ref t) = token {
        req = req.bearer_auth(t);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && effective_infra_auth_mode(&spec) == InfraAuthMode::Oidc
        && transport_verified
    {
        if let Some(fresh_tok) = resolve_infra_auth_token_with_verified_transport(
            &state,
            &spec,
            true,
            transport_verified,
        )
        .await
        {
            resp = client
                .post(&url)
                .bearer_auth(&fresh_tok)
                .send()
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))))?;
        }
    }
    let status = resp.status();
    let body = crate::peer_federation::read_bounded_json::<Value>(
        resp,
        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
    )
    .await
    .unwrap_or_else(|_| json!({ "ok": status.is_success() }));
    if !status.is_success() {
        return Err((StatusCode::BAD_GATEWAY, Json(body)));
    }
    Ok(Json(body))
}

/// `GET /api/v1/infras/{id}/remote-config` & `PUT /api/v1/infras/{id}/remote-config`
pub async fn api_get_infra_remote_config(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let spec = state
        .store
        .get_managed_infra(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let resolved_base = resolve_active_infra_base_url(&state, &spec).await;
    let base = resolved_base.trim_end_matches('/');
    let url = format!("{base}/infra/v1/config");
    crate::extensions::validate_outbound_http_url(&url, &[])
        .map_err(|e| (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e }))))?;
    let (pinned_client, transport_verified) = resolve_verified_infra_client_and_mode(
        &spec,
        &url,
        std::time::Duration::from_secs(6),
    )
    .await
    .map_err(|e| (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e }))))?;
    let client = match pinned_client {
        Some(c) => c,
        None => crate::net_security::build_lan_http_client(std::time::Duration::from_secs(6), false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))))?,
    };
    let token =
        resolve_infra_auth_token_with_verified_transport(&state, &spec, false, transport_verified)
            .await;
    let mut req = client.get(&url);
    if let Some(ref t) = token {
        req = req.bearer_auth(t);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && effective_infra_auth_mode(&spec) == InfraAuthMode::Oidc
        && transport_verified
    {
        if let Some(fresh_tok) = resolve_infra_auth_token_with_verified_transport(
            &state,
            &spec,
            true,
            transport_verified,
        )
        .await
        {
            resp = client
                .get(&url)
                .bearer_auth(&fresh_tok)
                .send()
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))))?;
        }
    }
    let body = crate::peer_federation::read_bounded_json::<Value>(
        resp,
        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
    )
    .await
    .unwrap_or(Value::Null);
    Ok(Json(body))
}

pub async fn api_put_infra_remote_config(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let spec = state
        .store
        .get_managed_infra(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let resolved_base = resolve_active_infra_base_url(&state, &spec).await;
    let base = resolved_base.trim_end_matches('/');
    let url = format!("{base}/infra/v1/config");
    crate::extensions::validate_outbound_http_url(&url, &[])
        .map_err(|e| (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e }))))?;
    let (pinned_client, transport_verified) = resolve_verified_infra_client_and_mode(
        &spec,
        &url,
        std::time::Duration::from_secs(8),
    )
    .await
    .map_err(|e| (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e }))))?;
    let client = match pinned_client {
        Some(c) => c,
        None => crate::net_security::build_lan_http_client(std::time::Duration::from_secs(8), false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))))?,
    };
    let token =
        resolve_infra_auth_token_with_verified_transport(&state, &spec, false, transport_verified)
            .await;
    let mut req = client.put(&url).json(&payload);
    if let Some(ref t) = token {
        req = req.bearer_auth(t);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && effective_infra_auth_mode(&spec) == InfraAuthMode::Oidc
        && transport_verified
    {
        if let Some(fresh_tok) = resolve_infra_auth_token_with_verified_transport(
            &state,
            &spec,
            true,
            transport_verified,
        )
        .await
        {
            resp = client
                .put(&url)
                .json(&payload)
                .bearer_auth(&fresh_tok)
                .send()
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))))?;
        }
    }
    let body = crate::peer_federation::read_bounded_json::<Value>(
        resp,
        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
    )
    .await
    .unwrap_or(Value::Null);
    Ok(Json(body))
}

#[derive(Debug, Default, Deserialize)]
pub struct TriggerInfraUpdateRequest {
    #[serde(default)]
    pub target_version: Option<String>,
    #[serde(default)]
    pub release_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default = "default_true_flag_local")]
    pub auto_restart: bool,
    #[serde(default)]
    pub dry_run: bool,
    /// When true (or when no GitHub Release asset is published yet), push a locally built `ae-infra` binary over SSH.
    #[serde(default)]
    pub prefer_ssh_push: bool,
    /// Set by automated fleet version sync so the remote daemon enforces its `auto_sync_to_client_version` policy.
    #[serde(default)]
    pub auto_triggered: bool,
}

fn default_true_flag_local() -> bool {
    true
}

fn find_local_metrodeck_daemon_binary() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("target/release/metrodeck-daemon"),
        PathBuf::from("target/debug/metrodeck-daemon"),
        PathBuf::from("../target/release/metrodeck-daemon"),
        PathBuf::from("../target/debug/metrodeck-daemon"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        let name = exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name == "metrodeck-daemon" {
            candidates.push(exe);
        }
    }
    candidates.into_iter().find(|p| p.exists() && p.is_file())
}

fn find_local_ae_infra_binary() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("../metrodeck-infra/main/target/release/metrodeck-infra"),
        PathBuf::from("../metrodeck-infra/main/target/debug/metrodeck-infra"),
        PathBuf::from("../../metrodeck-infra/main/target/release/metrodeck-infra"),
        PathBuf::from("../../metrodeck-infra/main/target/debug/metrodeck-infra"),
    ];
    candidates.into_iter().find(|p| p.exists() && p.is_file())
}

async fn send_authed_infra_post(
    state: &AppState,
    spec: &ManagedInfraSpec,
    client: &reqwest::Client,
    base: &str,
    path: &str,
    payload: Option<&Value>,
) -> Result<reqwest::Response, String> {
    let url = format!("{base}{path}");
    crate::extensions::validate_outbound_http_url(&url, &[])
        .map_err(|e| format!("blocked infra POST URL: {e}"))?;
    let effective_auth = effective_infra_auth_mode(spec);
    let (pinned_client, transport_verified) =
        resolve_verified_infra_client_and_mode(spec, &url, std::time::Duration::from_secs(60))
            .await?;
    let effective_client = pinned_client.as_ref().unwrap_or(client);
    let token = resolve_infra_auth_token_with_verified_transport(
        state,
        spec,
        false,
        transport_verified,
    )
    .await;
    let mut http_req = effective_client.post(&url);
    if let Some(body) = payload {
        http_req = http_req.json(body);
    }
    if let Some(ref t) = token {
        http_req = http_req.bearer_auth(t);
    }
    let mut resp = http_req.send().await.map_err(|e| e.to_string())?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && effective_auth == InfraAuthMode::Oidc {
        if let Some(fresh_tok) = resolve_infra_auth_token_with_verified_transport(
            state,
            spec,
            true,
            transport_verified,
        )
        .await
        {
            let mut retry_req = effective_client.post(&url).bearer_auth(&fresh_tok);
            if let Some(body) = payload {
                retry_req = retry_req.json(body);
            }
            if let Ok(retry_resp) = retry_req.send().await {
                resp = retry_resp;
            }
        }
    }
    Ok(resp)
}

/// Fallback updater for peer `metrodeck-daemon` instances that do not yet mount `/infra/v1/update`
/// (e.g. headless Homelab nodes running `v0.2.x` or `v0.3.0`). Uses the daemon's built-in
/// `/api/v1/system/update/check`, `/api/v1/system/update/apply`, and `/api/v1/system/restart`.
async fn trigger_peer_daemon_system_update(
    state: &AppState,
    spec: &ManagedInfraSpec,
    client: &reqwest::Client,
    base: &str,
    req: &TriggerInfraUpdateRequest,
) -> Option<Value> {
    let check_resp =
        send_authed_infra_post(state, spec, client, base, "/api/v1/system/update/check", None)
            .await
            .ok()?;
    let check_status = check_resp.status();
    if check_status == reqwest::StatusCode::NOT_FOUND
        || check_status == reqwest::StatusCode::METHOD_NOT_ALLOWED
    {
        return None;
    }
    let check_body = crate::peer_federation::read_bounded_json::<Value>(
        check_resp,
        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
    )
    .await
    .unwrap_or(Value::Null);
    if !check_status.is_success() {
        let status_label = if check_status == reqwest::StatusCode::UNAUTHORIZED
            || check_status == reqwest::StatusCode::FORBIDDEN
        {
            "unauthorized"
        } else {
            "check_failed"
        };
        let err_msg = check_body
            .get("error")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("Peer daemon update check returned HTTP {check_status}."));
        return Some(json!({
            "ok": false,
            "method": "peer_daemon_update",
            "result": {
                "status": status_label,
                "updated": false,
                "message": err_msg,
            }
        }));
    }

    let job_state = check_body
        .get("job")
        .and_then(|j| j.get("state"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(
        job_state,
        "checking" | "downloading" | "pulling" | "building" | "installing"
    ) {
        let msg = check_body
            .get("job")
            .and_then(|j| j.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("An update job is already in progress on this peer daemon.");
        return Some(json!({
            "ok": true,
            "method": "peer_daemon_update",
            "result": {
                "status": "updating",
                "updated": false,
                "message": msg,
            }
        }));
    }

    let check = check_body.get("check").unwrap_or(&Value::Null);
    let current_version = check
        .get("current_version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let available_version = check.get("available_version").and_then(Value::as_str);
    let update_available = check
        .get("update_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let restart_required = check
        .get("restart_required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let status_message = check
        .get("status_message")
        .and_then(Value::as_str)
        .unwrap_or("");

    if req.dry_run {
        let status = if update_available {
            "update_available"
        } else if restart_required {
            "restart_required"
        } else {
            "up_to_date"
        };
        return Some(json!({
            "ok": true,
            "method": "peer_daemon_update",
            "result": {
                "status": status,
                "updated": false,
                "current_version": current_version,
                "available_version": available_version,
                "restart_required": restart_required,
                "message": if status_message.is_empty() {
                    format!("Peer metrodeck-daemon is on v{}.", current_version.trim_start_matches(['v', 'V']))
                } else {
                    status_message.to_string()
                },
            }
        }));
    }

    if !update_available && !restart_required {
        return Some(json!({
            "ok": true,
            "method": "peer_daemon_update",
            "result": {
                "status": "up_to_date",
                "updated": false,
                "current_version": current_version,
                "available_version": available_version,
                "message": if status_message.is_empty() {
                    format!("Peer metrodeck-daemon is already up to date (v{}).", current_version.trim_start_matches(['v', 'V']))
                } else {
                    status_message.to_string()
                },
            }
        }));
    }

    if !update_available && restart_required {
        if req.auto_restart {
            match send_authed_infra_post(state, spec, client, base, "/api/v1/system/restart", None)
                .await
            {
                Ok(r) if r.status().is_success() => {
                    return Some(json!({
                        "ok": true,
                        "method": "peer_daemon_update",
                        "result": {
                            "status": "restarting",
                            "updated": true,
                            "restart_scheduled": true,
                            "current_version": current_version,
                            "message": "Newer metrodeck-daemon binary already installed on peer; restart scheduled (detached tmux sessions and database state are preserved).",
                        }
                    }));
                }
                Ok(r) => {
                    let st = r.status();
                    let body = crate::peer_federation::read_bounded_json::<Value>(
                        r,
                        crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
                    )
                    .await
                    .unwrap_or(Value::Null);
                    let err = body
                        .get("error")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| format!("Peer restart returned HTTP {st}."));
                    return Some(json!({
                        "ok": false,
                        "method": "peer_daemon_update",
                        "result": {
                            "status": "restart_failed",
                            "updated": false,
                            "message": err,
                        }
                    }));
                }
                Err(e) => {
                    return Some(json!({
                        "ok": false,
                        "method": "peer_daemon_update",
                        "result": {
                            "status": "restart_failed",
                            "updated": false,
                            "message": format!("Failed to request peer daemon restart: {e}"),
                        }
                    }));
                }
            }
        }
        return Some(json!({
            "ok": true,
            "method": "peer_daemon_update",
            "result": {
                "status": "restart_required",
                "updated": false,
                "restart_scheduled": false,
                "current_version": current_version,
                "message": "Newer metrodeck-daemon binary is installed on peer; restart required.",
            }
        }));
    }

    let apply_payload = json!({
        "strategy": "auto",
        "rebuild_dashboard": false,
        "auto_restart": req.auto_restart,
    });
    match send_authed_infra_post(
        state,
        spec,
        client,
        base,
        "/api/v1/system/update/apply",
        Some(&apply_payload),
    )
    .await
    {
        Ok(resp) => {
            let st = resp.status();
            let body = crate::peer_federation::read_bounded_json::<Value>(
                resp,
                crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
            )
            .await
            .unwrap_or(Value::Null);
            if st.is_success() {
                let target_label = available_version
                    .map(|v| format!("v{}", v.trim_start_matches(['v', 'V'])))
                    .unwrap_or_else(|| "latest release".to_string());
                let status = if req.auto_restart {
                    "updating_restarting"
                } else {
                    "updating"
                };
                Some(json!({
                    "ok": true,
                    "method": "peer_daemon_update",
                    "result": {
                        "status": status,
                        "updated": true,
                        "restart_scheduled": req.auto_restart,
                        "current_version": current_version,
                        "target_version": available_version,
                        "job": body.get("job").cloned().unwrap_or(Value::Null),
                        "message": format!(
                            "Started peer metrodeck-daemon update from v{} to {}{}. Detached tmux sessions and database state are preserved.",
                            current_version.trim_start_matches(['v', 'V']),
                            target_label,
                            if req.auto_restart { " with auto-restart" } else { "" }
                        ),
                    }
                }))
            } else if st == reqwest::StatusCode::CONFLICT {
                Some(json!({
                    "ok": true,
                    "method": "peer_daemon_update",
                    "result": {
                        "status": "updating",
                        "updated": false,
                        "message": body
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("An update job is already in progress on the peer daemon."),
                    }
                }))
            } else {
                let err = body
                    .get("error")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| format!("Peer daemon update apply returned HTTP {st}."));
                Some(json!({
                    "ok": false,
                    "method": "peer_daemon_update",
                    "result": {
                        "status": "update_failed",
                        "updated": false,
                        "message": err,
                    }
                }))
            }
        }
        Err(e) => Some(json!({
            "ok": false,
            "method": "peer_daemon_update",
            "result": {
                "status": "update_failed",
                "updated": false,
                "message": format!("Failed to trigger peer daemon update: {e}"),
            }
        })),
    }
}

fn set_infra_update_metadata(state: &AppState, id: &str, update_state: Option<&str>) {
    if let Ok(mut spec) = state.store.get_managed_infra(id) {
        let now = Utc::now();
        match update_state {
            Some(s) => {
                spec.metadata.insert("update_state".into(), s.to_string());
                spec.metadata
                    .insert("update_started_at".into(), now.to_rfc3339());
            }
            None => {
                spec.metadata.remove("update_state");
                spec.metadata.remove("update_started_at");
                spec.metadata.remove("update_message");
                spec.metadata.remove("update_target_version");
            }
        }
        spec.updated_at = now;
        let _ = state.store.update_managed_infra_if_exists(spec.clone());
        let cur_upd = spec.metadata.get("update_state").map(String::as_str);
        let _ = state.store.append_event(
            "infra.update_state_changed",
            Some(spec.id.clone()),
            None,
            json!({
                "infra_id": spec.id,
                "name": spec.name,
                "health": spec.health,
                "version": spec.version,
                "updating": crate::updater::is_active_update_state(cur_upd),
                "update_state": cur_upd,
                "update_message": spec.metadata.get("update_message"),
                "update_target_version": spec.metadata.get("update_target_version"),
                "update_started_at": spec.metadata.get("update_started_at"),
            }),
        );
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PeerAutoSyncCheck {
    pub is_local_hosted: bool,
    pub is_local_dev_binary: bool,
    pub env_disabled: bool,
    pub peer_auto_update_enabled: Option<bool>,
    pub peer_allow_client_ping_update: Option<bool>,
    pub peer_version: Option<String>,
    pub fleet_target_version: Option<String>,
}

/// Pure decision function for whether a local daemon should automatically push a target-pinned
/// self-update to a remote peer daemon (e.g. `homelab`) to match the highest client version.
pub(crate) fn should_auto_sync_peer_to_version(input: &PeerAutoSyncCheck) -> Option<String> {
    if input.is_local_hosted || input.is_local_dev_binary || input.env_disabled {
        return None;
    }
    if input.peer_auto_update_enabled == Some(false)
        || input.peer_allow_client_ping_update == Some(false)
    {
        return None;
    }
    let peer_sv = input
        .peer_version
        .as_deref()
        .and_then(crate::updater::SemVer::parse)?;
    let target_sv = input
        .fleet_target_version
        .as_deref()
        .and_then(crate::updater::SemVer::parse)?;
    if target_sv > peer_sv {
        Some(target_sv.to_string())
    } else {
        None
    }
}

const PEER_FLEET_AUTO_SYNC_COOLDOWN_SECS: u64 = 15 * 60;

static PEER_FLEET_AUTO_SYNC_COOLDOWN: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<(String, String), std::time::Instant>>,
> = std::sync::OnceLock::new();

fn peer_fleet_auto_sync_cooldowns(
) -> &'static std::sync::Mutex<std::collections::HashMap<(String, String), std::time::Instant>> {
    PEER_FLEET_AUTO_SYNC_COOLDOWN
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn parse_meta_bool(meta: &std::collections::BTreeMap<String, String>, key: &str) -> Option<bool> {
    meta.get(key).and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    })
}

/// Non-blocking background fleet auto-sync: when a remote peer daemon (like `homelab`) is
/// discovered or probed online running an older version than `max(local_daemon, highest_client)`,
/// trigger a cooldown-guarded target-pinned `/infra/v1/update` over its verified secure route.
pub(crate) fn maybe_schedule_peer_fleet_auto_update(
    state: &AppState,
    spec: &ManagedInfraSpec,
    reported_peer_version: Option<&str>,
) {
    let env_disabled = std::env::var("MDT_DISABLE_CLIENT_VERSION_AUTO_SYNC")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let fleet_target = crate::updater::effective_fleet_target_version().map(|v| v.to_string());
    let peer_version = reported_peer_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| spec.version.clone());

    let Some(target_ver) = should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
        is_local_hosted: spec.mode == ManagedInfraMode::LocalHosted || spec.id == "local-pc",
        is_local_dev_binary: crate::updater::is_local_dev_binary(),
        env_disabled,
        peer_auto_update_enabled: parse_meta_bool(&spec.metadata, "auto_update_enabled"),
        peer_allow_client_ping_update: parse_meta_bool(&spec.metadata, "allow_client_ping_update"),
        peer_version: peer_version.clone(),
        fleet_target_version: fleet_target,
    }) else {
        return;
    };

    let cooldown_key = (spec.id.clone(), target_ver.clone());
    let should_fire = {
        let mut guard = peer_fleet_auto_sync_cooldowns()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let in_cooldown = guard.get(&cooldown_key).is_some_and(|last| {
            now.duration_since(*last)
                < std::time::Duration::from_secs(PEER_FLEET_AUTO_SYNC_COOLDOWN_SECS)
        });
        if in_cooldown {
            false
        } else {
            if guard.len() > 256 {
                guard.retain(|_, last| {
                    now.duration_since(*last)
                        < std::time::Duration::from_secs(PEER_FLEET_AUTO_SYNC_COOLDOWN_SECS)
                });
            }
            guard.insert(cooldown_key, now);
            true
        }
    };
    if !should_fire {
        return;
    }

    let bg_state = state.clone();
    let bg_spec = spec.clone();
    let peer_ver_log = peer_version.unwrap_or_else(|| "unknown".into());
    tokio::spawn(async move {
        tracing::info!(
            infra_id = %bg_spec.id,
            infra_name = %bg_spec.name,
            peer_version = %peer_ver_log,
            target_version = %target_ver,
            "Auto-syncing remote daemon to highest client version"
        );
        let req = TriggerInfraUpdateRequest {
            target_version: Some(target_ver.clone()),
            release_url: None,
            sha256: None,
            auto_restart: true,
            dry_run: false,
            prefer_ssh_push: false,
            auto_triggered: true,
        };
        if let Ok(outcome) = trigger_infra_http_update_internal(&bg_state, &bg_spec, &req).await {
            let status = outcome
                .pointer("/result/status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            tracing::info!(
                infra_id = %bg_spec.id,
                infra_name = %bg_spec.name,
                target_version = %target_ver,
                status = %status,
                "Fleet peer auto-update request succeeded"
            );
            if matches!(status, "updating" | "updating_restarting" | "restarting") {
                set_infra_update_metadata(&bg_state, &bg_spec.id, Some("updating"));
                let _ = bg_state.store.append_event(
                    "infra.auto_update_triggered",
                    Some(bg_spec.id.clone()),
                    None,
                    json!({
                        "infra_id": bg_spec.id,
                        "name": bg_spec.name,
                        "from_version": peer_ver_log,
                        "target_version": target_ver,
                        "status": status,
                    }),
                );
                // Re-probe the peer shortly after its restart so its new version and sessions
                // immediately propagate to SQLite and emit `infra.health_changed` over SSE.
                let reprobe_state = bg_state.clone();
                let reprobe_id = bg_spec.id.clone();
                tokio::spawn(async move {
                    for delay_secs in [8u64, 10u64] {
                        tokio::time::sleep(std::time::Duration::from_secs(delay_secs)).await;
                        crate::peer_federation::invalidate_peer_cache_for_infra(&reprobe_id);
                        let peers = crate::peer_federation::discover_peer_daemons(&reprobe_state).await;
                        if peers.iter().any(|p| p.infra_id == reprobe_id) {
                            break;
                        }
                    }
                });
            }
        }
    });
}

/// Shared authenticated HTTP self-update helper used by both `POST /api/v1/infras/{id}/update`
/// and automated fleet client-version sync. Returns `Ok(response_json)` on a definitive HTTP
/// update outcome or `Err(Option<partial_result>)` when callers may try SSH fallback.
async fn trigger_infra_http_update_internal(
    state: &AppState,
    spec: &ManagedInfraSpec,
    req: &TriggerInfraUpdateRequest,
) -> Result<Value, Option<Value>> {
    let mut http_result: Option<Value> = None;
    let effective_auth = effective_infra_auth_mode(spec);
    let mut raw_candidates: Vec<String> = Vec::new();
    let mut push_unique = |raw: &str| {
        let norm = raw.trim().trim_end_matches('/').to_string();
        if !norm.is_empty() && !raw_candidates.iter().any(|c| c == &norm) {
            raw_candidates.push(norm);
        }
    };

    // 1. Prefer the live peer daemon URL already verified by `peer_federation` (which
    //    automatically selects the secure Tailscale/HTTPS route for OIDC peers).
    if let Some(peer) = crate::peer_federation::find_peer_for_target_infra(state, &spec.id).await {
        push_unique(&peer.base_url);
    }
    // 2. Include active resolved infra base URL, all configured endpoints, and daemon metadata.
    let resolved_base = resolve_active_infra_base_url(state, spec).await;
    push_unique(&resolved_base);
    for ep in collect_infra_probe_candidates(spec) {
        push_unique(&ep);
    }
    if let Some(meta_ep) = spec.metadata.get("daemon_endpoint") {
        push_unique(meta_ep);
    }
    if let Some(meta_eps) = spec.metadata.get("daemon_endpoints") {
        for ep in meta_eps.split(',') {
            push_unique(ep);
        }
    }

    // For OIDC peers, prefer verified secure transports (HTTPS / Tailscale / loopback) and
    // skip plaintext LAN HTTP whenever at least one secure endpoint exists so we never
    // fire an unauthenticated POST to plaintext LAN and overwrite a real auth result.
    let mut candidate_bases: Vec<String> = Vec::new();
    let mut skipped_insecure_oidc_bases: Vec<String> = Vec::new();
    if effective_auth == InfraAuthMode::Oidc {
        let mut secure_bases = Vec::new();
        let mut insecure_bases = Vec::new();
        for base in raw_candidates {
            if crate::peer_federation::is_secure_oidc_peer_transport(&base).await {
                secure_bases.push(base);
            } else {
                insecure_bases.push(base);
            }
        }
        if !secure_bases.is_empty() {
            candidate_bases = secure_bases;
        } else {
            skipped_insecure_oidc_bases = insecure_bases;
        }
    } else {
        candidate_bases = raw_candidates;
    }

    if candidate_bases.is_empty() && !skipped_insecure_oidc_bases.is_empty() {
        return Err(Some(json!({
            "status": "unauthorized",
            "updated": false,
            "message": format!(
                "Refused to send OIDC bearer token over plaintext HTTP ({}). Add an HTTPS or Tailscale endpoint for this machine.",
                skipped_insecure_oidc_bases.join(", ")
            ),
        })));
    }

    let payload = json!({
        "target_version": req.target_version,
        "release_url": req.release_url,
        "sha256": req.sha256,
        "requested_by_client_version": crate::updater::effective_fleet_target_version()
            .map(|v| v.to_string())
            .unwrap_or_else(|| crate::updater::DAEMON_VERSION.to_string()),
        "auto_restart": req.auto_restart,
        "dry_run": req.dry_run,
        "auto_triggered": req.auto_triggered,
    });
    if !candidate_bases.is_empty() {
        if let Ok(client) =
            crate::net_security::build_lan_http_client(std::time::Duration::from_secs(60), false)
        {
            for base in &candidate_bases {
                if let Ok(resp) = send_authed_infra_post(
                    state,
                    spec,
                    &client,
                    base,
                    "/infra/v1/update",
                    Some(&payload),
                )
                .await
                {
                    let status_code = resp.status();
                    if status_code.is_success() {
                        if let Ok(val) = crate::peer_federation::read_bounded_json::<Value>(
                            resp,
                            crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
                        )
                        .await
                        {
                            let status_str =
                                val.get("status").and_then(|v| v.as_str()).unwrap_or("");
                            let updated =
                                val.get("updated").and_then(|v| v.as_bool()).unwrap_or(false);
                            if updated
                                || matches!(
                                    status_str,
                                    "up_to_date"
                                        | "update_available"
                                        | "updating"
                                        | "updating_restarting"
                                        | "restarting"
                                        | "restart_required"
                                        | "policy_disabled"
                                )
                                || req.dry_run
                            {
                                return Ok(json!({
                                    "ok": true,
                                    "method": "http_self_update",
                                    "result": val,
                                }));
                            }
                            http_result = Some(val);
                        }
                    } else if matches!(
                        status_code,
                        reqwest::StatusCode::NOT_FOUND
                            | reqwest::StatusCode::METHOD_NOT_ALLOWED
                            | reqwest::StatusCode::NOT_IMPLEMENTED
                    ) {
                        // Older peer `metrodeck-daemon` instances (e.g. v0.2.x / v0.3.0) do not
                        // mount `/infra/v1/update` yet, but they already serve `/api/v1/system/update/*`.
                        if let Some(peer_outcome) =
                            trigger_peer_daemon_system_update(state, spec, &client, base, req).await
                        {
                            return Ok(peer_outcome);
                        }
                    } else if status_code == reqwest::StatusCode::UNAUTHORIZED
                        || status_code == reqwest::StatusCode::FORBIDDEN
                    {
                        let body = crate::peer_federation::read_bounded_json::<Value>(
                            resp,
                            crate::peer_federation::MAX_PEER_INFO_JSON_BYTES,
                        )
                        .await
                        .unwrap_or(Value::Null);
                        let raw_err = body
                            .get("error")
                            .and_then(Value::as_str)
                            .map(String::from)
                            .unwrap_or_else(|| {
                                format!(
                                    "Remote machine rejected update request (HTTP {status_code})."
                                )
                            });
                        let hint = if effective_auth == InfraAuthMode::Disabled {
                            " (This machine's saved auth mode is 'disabled'; reconnect with OIDC or Pairing Token.)"
                        } else if effective_auth == InfraAuthMode::Oidc
                            && raw_err.contains("missing Authorization")
                        {
                            " (No Google/OIDC ID token was available in this device's local vault — sign in under Settings → Account.)"
                        } else {
                            ""
                        };
                        http_result = Some(json!({
                            "status": "unauthorized",
                            "updated": false,
                            "message": format!("{raw_err}{hint}"),
                        }));
                    }
                }
            }
        }
    }

    Err(http_result)
}

/// `POST /api/v1/infras/{id}/update` — Ping a remote Infra or peer `metrodeck-daemon` to self-update
/// via `/infra/v1/update`, falling back automatically to `/api/v1/system/update/*` for older peer
/// daemons (`v0.2.x` / `v0.3.0`) and SSH atomic binary push when configured.
pub async fn api_trigger_infra_update(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<TriggerInfraUpdateRequest>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let spec = state
        .store
        .get_managed_infra(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    if spec.mode == ManagedInfraMode::LocalHosted || spec.id == "local-pc" {
        return Ok(Json(json!({
            "ok": true,
            "status": "local_daemon",
            "message": "Local Machine updates automatically with MetroDeck Desktop / metrodeck-daemon (use Settings → Updates).",
        })));
    }

    if !req.dry_run {
        set_infra_update_metadata(&state, &id, Some("updating"));
    }
    let auto_restart = req.auto_restart;
    let dry_run = req.dry_run;
    let outcome = execute_trigger_infra_update(state.clone(), spec, req).await;
    if !dry_run {
        let keep_updating = outcome.as_ref().ok().is_some_and(|Json(val)| {
            let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let res = val.get("result");
            let status = res
                .and_then(|r| r.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let restart_scheduled = res
                .and_then(|r| r.get("restart_scheduled"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let updated = res
                .and_then(|r| r.get("updated"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            ok && (restart_scheduled
                || (updated && auto_restart)
                || matches!(
                    status,
                    "updating" | "updating_restarting" | "restarting" | "downloading" | "installing"
                ))
        });
        if !keep_updating {
            set_infra_update_metadata(&state, &id, None);
        }
    }
    if let Ok(Json(ref val)) = outcome {
        if let Some(live_ver) = val.get("result").and_then(extract_probed_version) {
            if let Ok(mut current_spec) = state.store.get_managed_infra(&id) {
                if current_spec.version.as_deref() != Some(live_ver.as_str()) {
                    current_spec.version = Some(live_ver);
                    current_spec.updated_at = Utc::now();
                    let _ = state.store.update_managed_infra_if_exists(current_spec);
                }
            }
        }
    }
    outcome
}

async fn execute_trigger_infra_update(
    state: AppState,
    spec: ManagedInfraSpec,
    req: TriggerInfraUpdateRequest,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let http_result: Option<Value> = if !req.prefer_ssh_push {
        match trigger_infra_http_update_internal(&state, &spec, &req).await {
            Ok(outcome) => return Ok(Json(outcome)),
            Err(partial) => partial,
        }
    } else {
        None
    };

    // Fallback: SSH atomic binary push when a local compiled `metrodeck-daemon` (preferred, Model A)
    // or legacy `ae-infra` binary + ssh_target are available.
    let push_candidate: Option<(PathBuf, bool)> = spec
        .metadata
        .get("ssh_target")
        .filter(|s| !s.trim().is_empty())
        .and_then(|_| {
            let prefers_legacy_infra = spec.endpoint.contains(":8430")
                && !spec.metadata.contains_key("daemon_endpoint");
            if prefers_legacy_infra {
                find_local_ae_infra_binary()
                    .map(|p| (p, false))
                    .or_else(|| find_local_metrodeck_daemon_binary().map(|p| (p, true)))
            } else {
                find_local_metrodeck_daemon_binary()
                    .map(|p| (p, true))
                    .or_else(|| find_local_ae_infra_binary().map(|p| (p, false)))
            }
        });

    if let (Some(ssh_target), Some((local_bin, is_daemon_bin))) = (
        spec.metadata.get("ssh_target").filter(|s| !s.trim().is_empty()),
        push_candidate,
    ) {
        let ssh_port: u16 = spec
            .metadata
            .get("ssh_port")
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(22);
        let mut ssh_auth = SshInstallAuth {
            effective_key_path: None,
            ephemeral_key_file: None,
            askpass_script: None,
            askpass_secret: None,
            password_mode: false,
            linked_secret_id: spec.metadata.get("ssh_secret_id").cloned(),
        };
        let explicit_secret_id = spec.metadata.get("ssh_secret_id").map(String::as_str);
        if let Some((_name, pem)) =
            crate::secrets::resolve_ssh_key_for_target(&state, None, ssh_target, explicit_secret_id)
                .await
        {
            if let Ok(key_path) = crate::secrets::write_ephemeral_ssh_key(&state, &pem) {
                ssh_auth.effective_key_path = Some(key_path.to_string_lossy().to_string());
                ssh_auth.ephemeral_key_file = Some(key_path);
            }
        }

        let ssh_target = validate_ssh_target(ssh_target)
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
        let remote_staging = if is_daemon_bin {
            "~/.local/bin/metrodeck-daemon.new"
        } else {
            "~/.local/bin/ae-infra.new"
        };
        let mut scp = Command::new("scp");
        ssh_auth.apply_common(&mut scp, "-P", ssh_port);
        scp.arg("--")
            .arg(&local_bin)
            .arg(format!("{ssh_target}:{remote_staging}"));
        if let Ok(scp_out) = scp.output().await {
            if scp_out.status.success() {
                // Security (OPS-04): Atomically swap binary and restart ONLY via an existing
                // systemd unit (preserving configured auth flags, DB, and detached tmux sessions).
                let swap_cmd = if is_daemon_bin {
                    concat!(
                        "set -e; ",
                        "mkdir -p ~/.local/bin ~/.local/state/metrodeck && chmod 700 ~/.local/state/metrodeck; ",
                        "chmod +x ~/.local/bin/metrodeck-daemon.new; ",
                        "LIVE_BIN=\"$(systemctl --user show -p ExecStart --value ae-daemon.service 2>/dev/null | sed -n 's/.*path=\\([^ ;]*\\).*/\\1/p' | head -n 1)\"; ",
                        "[ -z \"$LIVE_BIN\" ] && LIVE_BIN=\"$HOME/.local/bin/metrodeck-daemon\"; ",
                        "cp -f \"$LIVE_BIN\" \"${LIVE_BIN}.prev\" 2>/dev/null || true; ",
                        "mv -f ~/.local/bin/metrodeck-daemon.new \"$LIVE_BIN\"; ",
                        "if systemctl --user is-active --quiet ae-daemon.service 2>/dev/null || systemctl --user cat ae-daemon.service >/dev/null 2>&1; then ",
                        "  systemctl --user restart ae-daemon.service; ",
                        "elif systemctl is-active --quiet ae-daemon.service 2>/dev/null || systemctl cat ae-daemon.service >/dev/null 2>&1; then ",
                        "  sudo -n systemctl restart ae-daemon.service; ",
                        "elif systemctl --user is-active --quiet metrodeck-daemon.service 2>/dev/null || systemctl --user cat metrodeck-daemon.service >/dev/null 2>&1; then ",
                        "  systemctl --user restart metrodeck-daemon.service; ",
                        "elif systemctl is-active --quiet metrodeck-daemon.service 2>/dev/null || systemctl cat metrodeck-daemon.service >/dev/null 2>&1; then ",
                        "  sudo -n systemctl restart metrodeck-daemon.service; ",
                        "else ",
                        "  echo 'Updated metrodeck-daemon binary, but no systemd ae-daemon/metrodeck-daemon unit was found to restart safely.' >&2; ",
                        "  exit 1; ",
                        "fi; ",
                        "sleep 1; \"$LIVE_BIN\" --version 2>/dev/null || true"
                    )
                } else {
                    concat!(
                        "set -e; ",
                        "mkdir -p ~/.local/state/metrodeck && chmod 700 ~/.local/state/metrodeck; ",
                        "chmod +x ~/.local/bin/ae-infra.new; ",
                        "cp -f ~/.local/bin/ae-infra ~/.local/bin/ae-infra.bak 2>/dev/null || true; ",
                        "mv -f ~/.local/bin/ae-infra.new ~/.local/bin/ae-infra; ",
                        "if systemctl is-active --quiet ae-infra 2>/dev/null || systemctl cat ae-infra >/dev/null 2>&1; then ",
                        "  sudo -n systemctl restart ae-infra; ",
                        "elif systemctl --user is-active --quiet ae-infra 2>/dev/null || systemctl --user cat ae-infra >/dev/null 2>&1; then ",
                        "  systemctl --user restart ae-infra; ",
                        "else ",
                        "  echo 'Updated ~/.local/bin/ae-infra, but no systemd ae-infra unit was found to restart safely; refusing to start unauthenticated ae-infra on 0.0.0.0:8430.' >&2; ",
                        "  exit 1; ",
                        "fi; ",
                        "sleep 1; ~/.local/bin/ae-infra --version 2>/dev/null || true"
                    )
                };
                let mut ssh = Command::new("ssh");
                ssh_auth.apply_common(&mut ssh, "-p", ssh_port);
                ssh.arg("--").arg(ssh_target).arg(swap_cmd);
                let swap_res = ssh.output().await;
                drop(ssh_auth);
                if let Ok(so) = swap_res {
                    if so.status.success() {
                        let bin_label = if is_daemon_bin {
                            "metrodeck-daemon (detached tmux sessions & database preserved)"
                        } else {
                            "ae-infra"
                        };
                        return Ok(Json(json!({
                            "ok": true,
                            "method": "ssh_binary_push",
                            "result": {
                                "status": "updating_restarting",
                                "updated": true,
                                "restart_scheduled": true,
                                "rollback_supported": true,
                                "message": format!("Pushed {} via SSH, backed up previous binary, and restarted {bin_label}.", local_bin.display()),
                            }
                        })));
                    } else {
                        let stderr = String::from_utf8_lossy(&so.stderr).trim().to_string();
                        return Ok(Json(json!({
                            "ok": false,
                            "method": "ssh_binary_push",
                            "result": {
                                "status": "restart_failed",
                                "updated": false,
                                "restart_scheduled": false,
                                "rollback_supported": true,
                                "message": if stderr.is_empty() {
                                    "Binary pushed via SSH, but systemd restart failed; refusing unauthenticated fallback launch.".to_string()
                                } else {
                                    stderr
                                },
                            }
                        })));
                    }
                }
            }
        }
    }

    Ok(Json(json!({
        "ok": false,
        "method": "http_self_update",
        "result": http_result.unwrap_or_else(|| json!({
            "status": "unavailable",
            "updated": false,
            "message": "Could not reach /infra/v1/update or peer /api/v1/system/update/check, and no SSH binary push fallback was available.",
        })),
    })))
}

// -----------------------------------------------------------------------------
// 1-Click Tailscale Setup (Local PC & Remote SSH Infras)
// -----------------------------------------------------------------------------

const TAILSCALE_ADMIN_MACHINES_URL: &str = "https://login.tailscale.com/admin/machines";

fn validate_tailscale_custom_routes(raw: Option<&str>) -> Result<String, String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let mut normalized = Vec::new();
    for part in trimmed.split(',') {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((ip_str, prefix_str)) = entry.split_once('/') else {
            return Err(format!(
                "invalid Tailscale route '{entry}': expected CIDR notation (e.g. 192.168.1.0/24)"
            ));
        };
        let ip: std::net::IpAddr = ip_str.parse().map_err(|_| {
            format!("invalid IP address '{ip_str}' in Tailscale route '{entry}'")
        })?;
        let prefix: u8 = prefix_str.parse().map_err(|_| {
            format!("invalid CIDR prefix '{prefix_str}' in Tailscale route '{entry}'")
        })?;
        let max_prefix = match ip {
            std::net::IpAddr::V4(_) => 32,
            std::net::IpAddr::V6(_) => 128,
        };
        if prefix > max_prefix {
            return Err(format!(
                "CIDR prefix '/{prefix}' exceeds /{max_prefix} in Tailscale route '{entry}'"
            ));
        }
        normalized.push(format!("{ip}/{prefix}"));
    }
    Ok(normalized.join(","))
}

fn build_linux_tailscale_setup_script(
    advertise_lan_subnet: bool,
    custom_routes: Option<&str>,
    enable_ssh: bool,
) -> Result<String, String> {
    let adv_flag = if advertise_lan_subnet { "1" } else { "0" };
    let ssh_flag = if enable_ssh { "1" } else { "0" };
    let custom_r = validate_tailscale_custom_routes(custom_routes)?;
    Ok(format!(
        r#"set -u
IFS= read -r _AE_SUDO_PW || _AE_SUDO_PW=""
IFS= read -r _AE_TS_AUTH_KEY || _AE_TS_AUTH_KEY=""
export DEBIAN_FRONTEND=noninteractive

run_sudo() {{
  if [ "$(id -u)" -eq 0 ]; then
    "$@"
  elif sudo -n true 2>/dev/null; then
    sudo -n "$@"
  elif [ -n "$_AE_SUDO_PW" ]; then
    printf '%s\n' "$_AE_SUDO_PW" | sudo -S -p '' "$@"
  else
    echo "AE_NEEDS_SUDO_PASSWORD=1"
    exit 42
  fi
}}

if [ "$(id -u)" -ne 0 ] && ! sudo -n true 2>/dev/null; then
  if [ -z "$_AE_SUDO_PW" ]; then
    echo "AE_NEEDS_SUDO_PASSWORD=1"
    exit 42
  fi
  if ! printf '%s\n' "$_AE_SUDO_PW" | sudo -S -p '' -v 2>/dev/null; then
    echo "AE_SUDO_BAD_PASSWORD=1"
    echo "Incorrect sudo password."
    exit 43
  fi
fi

if ! command -v tailscale >/dev/null 2>&1; then
  echo "Installing Tailscale via official installer..."
  run_sudo sh -c 'curl -fsSL https://tailscale.com/install.sh | sh'
fi

if command -v tailscale >/dev/null 2>&1; then
  echo "AE_TS_INSTALLED=1"
else
  echo "AE_TS_INSTALLED=0"
  echo "Tailscale installation failed."
  exit 1
fi

run_sudo systemctl enable --now tailscaled >/dev/null 2>&1 || run_sudo service tailscaled start >/dev/null 2>&1 || true

_AE_ROUTE='{custom_r}'
if [ "{adv_flag}" = "1" ]; then
  _AE_NIC="$(ip -4 route show default 2>/dev/null | awk '{{print $5; exit}}')"
  if [ -z "$_AE_ROUTE" ] && [ -n "$_AE_NIC" ]; then
    _AE_ROUTE="$(ip -4 route show dev "$_AE_NIC" proto kernel scope link 2>/dev/null | awk '{{print $1; exit}}')"
  fi
  if [ -n "$_AE_ROUTE" ]; then
    echo "Enabling IPv4/IPv6 forwarding and subnet routing for $_AE_ROUTE..."
    printf 'net.ipv4.ip_forward = 1\nnet.ipv6.conf.all.forwarding = 1\n' | run_sudo tee /etc/sysctl.d/99-tailscale.conf >/dev/null
    run_sudo sysctl -p /etc/sysctl.d/99-tailscale.conf >/dev/null 2>&1 || true
    if [ -n "$_AE_NIC" ] && command -v ethtool >/dev/null 2>&1; then
      run_sudo ethtool -K "$_AE_NIC" rx-udp-gro-forwarding on rx-gro-list off >/dev/null 2>&1 || true
      if [ -d /etc/networkd-dispatcher/routable.d ]; then
        printf '#!/bin/sh\nethtool -K %s rx-udp-gro-forwarding on rx-gro-list off\n' "$_AE_NIC" | run_sudo tee /etc/networkd-dispatcher/routable.d/50-tailscale >/dev/null
        run_sudo chmod 755 /etc/networkd-dispatcher/routable.d/50-tailscale >/dev/null 2>&1 || true
      fi
    fi
    echo "AE_TS_ROUTE=$_AE_ROUTE"
  fi
fi

set -- tailscale up --timeout=10s
if [ -n "$_AE_ROUTE" ]; then
  set -- "$@" "--advertise-routes=$_AE_ROUTE"
fi
if [ "{ssh_flag}" = "1" ]; then
  set -- "$@" "--ssh"
fi
if [ -n "$_AE_TS_AUTH_KEY" ]; then
  set -- "$@" "--authkey=$_AE_TS_AUTH_KEY"
fi

echo "Running tailscale up..."
_UP_OUT="$(run_sudo "$@" 2>&1 || true)"
printf '%s\n' "$_UP_OUT"

_AUTH_URL="$(printf '%s\n' "$_UP_OUT" | grep -Eo 'https://login\.tailscale\.com/[a-zA-Z0-9/_-]+' | head -n 1 || true)"
_STATUS_JSON="$(tailscale status --json 2>/dev/null || true)"
if [ -n "$_STATUS_JSON" ]; then
  if [ -z "$_AUTH_URL" ]; then
    _AUTH_URL="$(printf '%s' "$_STATUS_JSON" | grep -Eo 'https://login\.tailscale\.com/[a-zA-Z0-9/_-]+' | head -n 1 || true)"
  fi
  _TS_IP="$(tailscale ip -4 2>/dev/null | head -n 1 || true)"
  _TS_DNS="$(printf '%s' "$_STATUS_JSON" | sed -n 's/.*"DNSName"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 | sed 's/\.$//')"
  _TS_STATE="$(printf '%s' "$_STATUS_JSON" | sed -n 's/.*"BackendState"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  [ -n "$_TS_IP" ] && echo "AE_TS_IP=$_TS_IP"
  [ -n "$_TS_DNS" ] && echo "AE_TS_DNS=$_TS_DNS"
  if [ "$_TS_STATE" = "Running" ] || [ -n "$_TS_IP" ]; then
    echo "AE_TS_ACTIVE=1"
  else
    echo "AE_TS_ACTIVE=0"
  fi
fi
[ -n "$_AUTH_URL" ] && echo "AE_TS_AUTH_URL=$_AUTH_URL"
unset _AE_SUDO_PW _AE_TS_AUTH_KEY
"#
    ))
}

fn extract_tailscale_login_url(text: &str) -> Option<String> {
    let idx = text.find("https://login.tailscale.com/")?;
    let rest = &text[idx..];
    let url: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ')')
        .collect();
    if url.len() > "https://login.tailscale.com/".len() {
        Some(url)
    } else {
        None
    }
}

fn parse_tailscale_setup_output(stdout: &str, stderr: &str) -> SetupTailscaleResponse {
    let mut installed = false;
    let mut active = false;
    let mut ip: Option<String> = None;
    let mut dns_name: Option<String> = None;
    let mut auth_url: Option<String> = None;
    let mut advertised_subnet: Option<String> = None;
    let mut needs_sudo_password = false;
    let mut bad_sudo_password = false;
    let mut clean_lines: Vec<String> = Vec::new();

    for line in stdout.lines().chain(stderr.lines()) {
        let trimmed = line.trim();
        if trimmed == "AE_NEEDS_SUDO_PASSWORD=1" {
            needs_sudo_password = true;
            continue;
        }
        if trimmed == "AE_SUDO_BAD_PASSWORD=1" {
            bad_sudo_password = true;
            needs_sudo_password = true;
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_TS_INSTALLED=") {
            installed = v.trim() == "1";
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_TS_ACTIVE=") {
            active = v.trim() == "1";
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_TS_IP=") {
            let s = v.trim();
            if !s.is_empty() {
                ip = Some(s.to_string());
                installed = true;
                active = true;
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_TS_DNS=") {
            let s = v.trim().trim_end_matches('.');
            if !s.is_empty() {
                dns_name = Some(s.to_string());
                installed = true;
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_TS_AUTH_URL=") {
            let s = v.trim();
            if !s.is_empty() {
                auth_url = Some(s.to_string());
                installed = true;
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_TS_ROUTE=") {
            let s = v.trim();
            if !s.is_empty() {
                advertised_subnet = Some(s.to_string());
            }
            continue;
        }
        if !trimmed.is_empty() {
            clean_lines.push(line.to_string());
        }
    }

    if auth_url.is_none() {
        auth_url = extract_tailscale_login_url(stdout)
            .or_else(|| extract_tailscale_login_url(stderr));
    }

    let ok = !needs_sudo_password && !bad_sudo_password && (active || auth_url.is_some() || installed);
    let output = if bad_sudo_password {
        "Incorrect sudo password — please check your sudo password and try again.".into()
    } else if needs_sudo_password {
        "Root permission required to install/configure Tailscale. Enter your host sudo password (used strictly in memory via stdin) and click Run again.".into()
    } else if clean_lines.is_empty() {
        if active {
            format!(
                "Tailscale is online{}",
                ip.as_deref()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default()
            )
        } else if let Some(ref u) = auth_url {
            format!("Tailscale installed! Open {u} to authorize this machine.")
        } else {
            "Tailscale setup completed.".into()
        }
    } else {
        clean_lines.join("\n")
    };

    SetupTailscaleResponse {
        ok,
        installed,
        active,
        ip,
        dns_name,
        auth_url,
        advertised_subnet,
        needs_sudo_password,
        admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
        output,
        infra: None,
    }
}

async fn run_remote_tailscale_setup(
    ssh_auth: &SshInstallAuth,
    target: &str,
    ssh_port: u16,
    req: &SetupTailscaleRequest,
) -> SetupTailscaleResponse {
    let script = match build_linux_tailscale_setup_script(
        req.advertise_lan_subnet,
        req.custom_routes.as_deref(),
        req.enable_ssh,
    ) {
        Ok(s) => s,
        Err(e) => {
            return SetupTailscaleResponse {
                ok: false,
                installed: false,
                active: false,
                ip: None,
                dns_name: None,
                auth_url: None,
                advertised_subnet: None,
                needs_sudo_password: false,
                admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
                output: e,
                infra: None,
            };
        }
    };
    let target = match validate_ssh_target(target) {
        Ok(t) => t,
        Err(e) => {
            return SetupTailscaleResponse {
                ok: false,
                installed: false,
                active: false,
                ip: None,
                dns_name: None,
                auth_url: None,
                advertised_subnet: None,
                needs_sudo_password: false,
                admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
                output: e,
                infra: None,
            };
        }
    };
    let mut cmd = Command::new("ssh");
    ssh_auth.apply_common(&mut cmd, "-p", ssh_port);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("--")
        .arg(target)
        .arg(format!("bash -s <<'__AE_TS_EOF__'\n{script}\n__AE_TS_EOF__"));

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return SetupTailscaleResponse {
                ok: false,
                installed: false,
                active: false,
                ip: None,
                dns_name: None,
                auth_url: None,
                advertised_subnet: None,
                needs_sudo_password: false,
                admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
                output: format!("Failed to spawn ssh: {e}"),
                infra: None,
            };
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let sudo_line = req
            .sudo_password
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let auth_line = req
            .auth_key
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let payload = format!("{sudo_line}\n{auth_line}\n");
        let _ = stdin.write_all(payload.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    match tokio::time::timeout(std::time::Duration::from_secs(120), child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            parse_tailscale_setup_output(&stdout, &stderr)
        }
        Ok(Err(e)) => SetupTailscaleResponse {
            ok: false,
            installed: false,
            active: false,
            ip: None,
            dns_name: None,
            auth_url: None,
            advertised_subnet: None,
            needs_sudo_password: false,
            admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
            output: format!("SSH Tailscale setup error: {e}"),
            infra: None,
        },
        Err(_) => SetupTailscaleResponse {
            ok: false,
            installed: false,
            active: false,
            ip: None,
            dns_name: None,
            auth_url: None,
            advertised_subnet: None,
            needs_sudo_password: false,
            admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
            output: "Timed out after 120s running Tailscale setup over SSH.".into(),
            infra: None,
        },
    }
}

/// `POST /api/v1/local-infra/tailscale/setup` — 1-Click Tailscale install & join on THIS PC (Linux/WSL/Windows/macOS).
pub async fn api_setup_local_tailscale(
    State(state): State<AppState>,
    Json(req): Json<SetupTailscaleRequest>,
) -> Result<Json<SetupTailscaleResponse>, (StatusCode, Json<Value>)> {
    // Option 1: On WSL2, install the Windows Tailscale desktop client via winget.exe when requested
    let is_wsl = std::fs::read_to_string("/proc/version")
        .map(|s| s.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false);
    if req.install_windows_client && is_wsl {
        let winget = Command::new("winget.exe")
            .args([
                "install",
                "-e",
                "--id",
                "Tailscale.Tailscale",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ])
            .output()
            .await;
        let ts = detect_tailscale_summary();
        let (ok, output) = match winget {
            Ok(out) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout).trim(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                (
                    out.status.success() || ts.installed,
                    if combined.trim().is_empty() {
                        "Triggered Windows Tailscale installer via winget.".into()
                    } else {
                        combined.trim().to_string()
                    },
                )
            }
            Err(e) => (
                false,
                format!("Could not invoke winget.exe ({e}). Download from https://tailscale.com/download/windows"),
            ),
        };
        return Ok(Json(SetupTailscaleResponse {
            ok,
            installed: ts.installed || ok,
            active: ts.active,
            ip: ts.ip,
            dns_name: ts.dns_name,
            auth_url: None,
            advertised_subnet: None,
            needs_sudo_password: false,
            admin_console_url: TAILSCALE_ADMIN_MACHINES_URL.into(),
            output,
            infra: None,
        }));
    }

    // Option 2: Native Linux / WSL Tailscale install + join via stdin secrets
    let script = build_linux_tailscale_setup_script(
        req.advertise_lan_subnet,
        req.custom_routes.as_deref(),
        req.enable_ssh,
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
    let mut cmd = Command::new("bash");
    cmd.args(["-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("Failed to spawn bash: {e}") })),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let sudo_line = req
            .sudo_password
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let auth_line = req
            .auth_key
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let payload = format!("{sudo_line}\n{auth_line}\n");
        let _ = stdin.write_all(payload.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let out = tokio::time::timeout(std::time::Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(json!({ "ok": false, "error": "Local Tailscale setup timed out after 120s" })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("Local Tailscale setup error: {e}") })),
            )
        })?;

    let mut res = parse_tailscale_setup_output(
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    );
    let summary = detect_tailscale_summary();
    if summary.installed {
        res.installed = true;
    }
    if summary.active {
        res.active = true;
    }
    if res.ip.is_none() {
        res.ip = summary.ip;
    }
    if res.dns_name.is_none() {
        res.dns_name = summary.dns_name;
    }

    // Refresh local-pc Infra endpoints if local hosting is enabled
    let mut local_cfg = get_local_infra_config(&state);
    if local_cfg.enabled {
        let endpoints = detect_local_endpoints_with_tls(
            &local_cfg.bind_addr,
            local_cfg.public_url.as_deref(),
            state_tls_enabled(&state),
        );
        local_cfg.endpoints = endpoints.clone();
        local_cfg.updated_at = Utc::now();
        let _ = state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg);
        if let Ok(mut existing) = state.store.get_managed_infra("local-pc") {
            existing.endpoints = endpoints;
            existing.updated_at = Utc::now();
            let _ = state.store.update_managed_infra_if_exists(existing);
        }
    }

    Ok(Json(res))
}

/// `POST /api/v1/infras/{id}/tailscale/setup` — 1-Click Tailscale & LAN Subnet Router setup on a remote Infra over SSH.
pub async fn api_setup_infra_tailscale(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetupTailscaleRequest>,
) -> Result<Json<SetupTailscaleResponse>, (StatusCode, Json<Value>)> {
    let mut infra = state.store.get_managed_infra(&id).map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
    })?;

    if infra.mode == ManagedInfraMode::LocalHosted || infra.id == "local-pc" {
        return api_setup_local_tailscale(State(state), Json(req)).await;
    }

    let ssh_target = infra
        .metadata
        .get("ssh_target")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "This Infra does not have an ssh_target recorded in metadata. Connect or install it over SSH first."
                })),
            )
        })?;
    let ssh_port: u16 = infra
        .metadata
        .get("ssh_port")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(22);

    // Resolve SSH authentication from linked Vault SSH key, optional ssh_password, or host default keys.
    let mut ssh_auth = SshInstallAuth {
        effective_key_path: None,
        ephemeral_key_file: None,
        askpass_script: None,
        askpass_secret: None,
        password_mode: false,
        linked_secret_id: infra.metadata.get("ssh_secret_id").cloned(),
    };

    let explicit_secret_id = infra.metadata.get("ssh_secret_id").map(String::as_str);
    if let Some(pw) = req.ssh_password.as_deref().filter(|s| !s.is_empty()) {
        let askpass = crate::secrets::write_ephemeral_ssh_askpass(&state).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        ssh_auth.askpass_script = Some(askpass);
        ssh_auth.askpass_secret = Some(pw.to_string());
        ssh_auth.password_mode = true;
    } else if let Some((_name, pem)) =
        crate::secrets::resolve_ssh_key_for_target(&state, None, &ssh_target, explicit_secret_id)
            .await
    {
        if let Ok(key_path) = crate::secrets::write_ephemeral_ssh_key(&state, &pem) {
            ssh_auth.effective_key_path = Some(key_path.to_string_lossy().to_string());
            ssh_auth.ephemeral_key_file = Some(key_path);
        }
    }

    let mut res = run_remote_tailscale_setup(&ssh_auth, &ssh_target, ssh_port, &req).await;
    drop(ssh_auth);

    // Immediately probe & register discovered Tailscale endpoints on the Infra spec!
    let infra_port: u16 = infra
        .endpoint
        .rsplit(':')
        .next()
        .and_then(|s| s.split('/').next())
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8430);
    let preferred_conn = infra
        .metadata
        .get("preferred_connectivity")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "tailscale".into());
    let ts_prio = if preferred_conn == "tailscale" { 5 } else { 20 };

    if let Some(ref dns) = res.dns_name {
        let url = format!("http://{dns}:{infra_port}");
        if !infra.endpoints.iter().any(|e| e.url == url) {
            infra.endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url,
                priority: ts_prio,
            });
        }
    }
    if let Some(ref ip) = res.ip {
        let url = format!("http://{ip}:{infra_port}");
        if !infra.endpoints.iter().any(|e| e.url == url) {
            infra.endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url,
                priority: ts_prio.saturating_add(2),
            });
        }
    }
    if res.active || res.auth_url.is_some() {
        infra.metadata.insert("tailscale".into(), "true".into());
    }
    if let Some(ref subnet) = res.advertised_subnet {
        infra
            .metadata
            .insert("tailscale_subnet".into(), subnet.clone());
    }

    // Also run a live `/infra/v1/info` probe to pull any updated endpoints from ae-infra
    if let Ok((_, info)) = probe_remote_infra_endpoints(
        &infra,
        None,
        std::time::Duration::from_secs(4),
    )
    .await
    {
        let raw_discovered: Vec<InfraEndpointCandidate> = info
            .get("endpoints")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let discovered = prune_virtual_bridge_candidates(filter_safe_probed_endpoints(
            &infra.endpoint,
            &infra.endpoints,
            raw_discovered,
        ));
        for ep in discovered {
            if !infra.endpoints.iter().any(|e| e.url == ep.url) {
                infra.endpoints.push(ep);
            }
        }
        if let Some(v) = extract_probed_version(&info) {
            infra.version = Some(v);
        }
        infra.health = HealthState::Healthy;
        infra.last_seen_at = Some(Utc::now());
    }
    infra.endpoints = prune_virtual_bridge_candidates(infra.endpoints);
    infra.endpoints.sort_by_key(|e| e.priority);
    infra.updated_at = Utc::now();

    if let Ok(Some((saved, _))) = state.store.update_managed_infra_if_exists(infra) {
        res.infra = Some(saved);
    }

    Ok(Json(res))
}

// -----------------------------------------------------------------------------
// 1-Click NetBird Setup (Local PC & Remote SSH Infras)
// -----------------------------------------------------------------------------

const NETBIRD_ADMIN_CONSOLE_URL: &str = "https://app.netbird.io/peers";

fn validate_netbird_management_url(raw: Option<&str>) -> Result<String, String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`' | '$' | '\\' | ';' | '|' | '&')
    }) {
        return Err("invalid NetBird management_url: contains forbidden shell characters".into());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid NetBird management_url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("NetBird management_url must start with https:// or http://".into());
    }
    if parsed.host_str().is_none() {
        return Err("NetBird management_url must include a host".into());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn build_linux_netbird_setup_script(management_url: Option<&str>) -> Result<String, String> {
    let mgmt_clean = validate_netbird_management_url(management_url)?;
    Ok(format!(
        r#"set -u
IFS= read -r _AE_SUDO_PW || _AE_SUDO_PW=""
IFS= read -r _AE_NB_SETUP_KEY || _AE_NB_SETUP_KEY=""
export DEBIAN_FRONTEND=noninteractive

run_sudo() {{
  if [ "$(id -u)" -eq 0 ]; then
    "$@"
  elif sudo -n true 2>/dev/null; then
    sudo -n "$@"
  elif [ -n "$_AE_SUDO_PW" ]; then
    printf '%s\n' "$_AE_SUDO_PW" | sudo -S -p '' "$@"
  else
    echo "AE_NEEDS_SUDO_PASSWORD=1"
    exit 42
  fi
}}

if [ "$(id -u)" -ne 0 ] && ! sudo -n true 2>/dev/null; then
  if [ -z "$_AE_SUDO_PW" ]; then
    echo "AE_NEEDS_SUDO_PASSWORD=1"
    exit 42
  fi
  if ! printf '%s\n' "$_AE_SUDO_PW" | sudo -S -p '' -v 2>/dev/null; then
    echo "AE_SUDO_BAD_PASSWORD=1"
    echo "Incorrect sudo password."
    exit 43
  fi
fi

if ! command -v netbird >/dev/null 2>&1; then
  echo "Installing NetBird via official installer..."
  run_sudo sh -c 'curl -fsSL https://pkgs.netbird.io/install.sh | sh'
fi

if command -v netbird >/dev/null 2>&1; then
  echo "AE_NB_INSTALLED=1"
else
  echo "AE_NB_INSTALLED=0"
  echo "NetBird installation failed."
  exit 1
fi

run_sudo netbird service install >/dev/null 2>&1 || true
run_sudo netbird service start >/dev/null 2>&1 || run_sudo systemctl enable --now netbird >/dev/null 2>&1 || true

_AE_NB_MGMT='{mgmt_clean}'
set -- netbird up
if [ -n "$_AE_NB_MGMT" ]; then
  set -- "$@" "--management-url" "$_AE_NB_MGMT"
  echo "AE_NB_MGMT_URL=$_AE_NB_MGMT"
fi
if [ -n "$_AE_NB_SETUP_KEY" ]; then
  set -- "$@" "--setup-key" "$_AE_NB_SETUP_KEY"
  _NB_TIMEOUT="30s"
else
  _NB_TIMEOUT="12s"
fi

echo "Running netbird up..."
if command -v timeout >/dev/null 2>&1; then
  _UP_OUT="$(timeout "$_NB_TIMEOUT" run_sudo "$@" 2>&1 || true)"
else
  _UP_OUT="$(run_sudo "$@" 2>&1 || true)"
fi
printf '%s\n' "$_UP_OUT"

_AUTH_URL="$(printf '%s\n' "$_UP_OUT" | grep -Eo 'https://[^[:space:]"'\'')>]+' | grep -Ev 'pkgs\.netbird\.io|docs\.netbird\.io|github\.com/netbirdio' | head -n 1 || true)"
_STATUS_JSON="$(netbird status --json 2>/dev/null || run_sudo netbird status --json 2>/dev/null || true)"
if [ -n "$_STATUS_JSON" ]; then
  _NB_IP="$(printf '%s' "$_STATUS_JSON" | sed -n 's/.*"netbirdIp"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 | cut -d'/' -f1)"
  _NB_FQDN="$(printf '%s' "$_STATUS_JSON" | sed -n 's/.*"fqdn"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 | sed 's/\.$//')"
  [ -n "$_NB_IP" ] && echo "AE_NB_IP=$_NB_IP"
  [ -n "$_NB_FQDN" ] && echo "AE_NB_FQDN=$_NB_FQDN"
  if printf '%s' "$_STATUS_JSON" | grep -Eq '"connected"[[:space:]]*:[[:space:]]*true' || [ -n "$_NB_IP" ]; then
    echo "AE_NB_ACTIVE=1"
  else
    echo "AE_NB_ACTIVE=0"
  fi
else
  _STATUS_TXT="$(netbird status 2>/dev/null || run_sudo netbird status 2>/dev/null || true)"
  if [ -n "$_STATUS_TXT" ]; then
    _NB_IP="$(printf '%s\n' "$_STATUS_TXT" | sed -n 's/^[[:space:]]*NetBird IP:[[:space:]]*\([^[:space:]\/]*\).*/\1/p' | head -n 1)"
    _NB_FQDN="$(printf '%s\n' "$_STATUS_TXT" | sed -n 's/^[[:space:]]*FQDN:[[:space:]]*\([^[:space:]]*\).*/\1/p' | head -n 1 | sed 's/\.$//')"
    [ -n "$_NB_IP" ] && echo "AE_NB_IP=$_NB_IP"
    [ -n "$_NB_FQDN" ] && echo "AE_NB_FQDN=$_NB_FQDN"
    if printf '%s\n' "$_STATUS_TXT" | grep -Eqi 'Management:[[:space:]]*Connected' || [ -n "$_NB_IP" ]; then
      echo "AE_NB_ACTIVE=1"
    else
      echo "AE_NB_ACTIVE=0"
    fi
  fi
fi
[ -n "$_AUTH_URL" ] && echo "AE_NB_AUTH_URL=$_AUTH_URL"
unset _AE_SUDO_PW _AE_NB_SETUP_KEY
"#
    ))
}

fn extract_netbird_login_url(text: &str) -> Option<String> {
    let mut best_fallback: Option<String> = None;
    for line in text.lines() {
        let mut rest = line;
        while let Some(idx) = rest.find("https://").or_else(|| rest.find("http://")) {
            let candidate_slice = &rest[idx..];
            let url: String = candidate_slice
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ')' && *c != '>')
                .collect();
            let lower = url.to_ascii_lowercase();
            let skip = lower.contains("pkgs.netbird.io")
                || lower.contains("docs.netbird.io")
                || lower.contains("github.com/netbirdio")
                || url.len() <= "https://a.b".len();
            if !skip {
                if lower.contains("netbird.io")
                    || lower.contains("login")
                    || lower.contains("auth")
                    || lower.contains("device")
                    || lower.contains("oauth")
                    || lower.contains("sso")
                {
                    return Some(url);
                }
                if best_fallback.is_none() {
                    best_fallback = Some(url.clone());
                }
            }
            let advance = idx + url.len().max(7);
            if advance >= rest.len() {
                break;
            }
            rest = &rest[advance..];
        }
    }
    best_fallback
}

fn parse_netbird_setup_output(
    stdout: &str,
    stderr: &str,
    requested_management_url: Option<&str>,
) -> SetupNetbirdResponse {
    let mut installed = false;
    let mut active = false;
    let mut ip: Option<String> = None;
    let mut fqdn: Option<String> = None;
    let mut management_url: Option<String> = requested_management_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut auth_url: Option<String> = None;
    let mut needs_sudo_password = false;
    let mut bad_sudo_password = false;
    let mut clean_lines: Vec<String> = Vec::new();

    for line in stdout.lines().chain(stderr.lines()) {
        let trimmed = line.trim();
        if trimmed == "AE_NEEDS_SUDO_PASSWORD=1" {
            needs_sudo_password = true;
            continue;
        }
        if trimmed == "AE_SUDO_BAD_PASSWORD=1" {
            bad_sudo_password = true;
            needs_sudo_password = true;
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_NB_INSTALLED=") {
            installed = v.trim() == "1";
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_NB_ACTIVE=") {
            active = v.trim() == "1";
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_NB_IP=") {
            let s = v.trim().split('/').next().unwrap_or("").trim();
            if !s.is_empty() && s != "-" && s.to_ascii_lowercase() != "n/a" {
                ip = Some(s.to_string());
                installed = true;
                active = true;
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_NB_FQDN=") {
            let s = v.trim().trim_end_matches('.');
            if !s.is_empty() && s != "-" && s.to_ascii_lowercase() != "n/a" {
                fqdn = Some(s.to_string());
                installed = true;
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_NB_MGMT_URL=") {
            let s = v.trim();
            if !s.is_empty() {
                management_url = Some(s.to_string());
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("AE_NB_AUTH_URL=") {
            let s = v.trim();
            if !s.is_empty() {
                auth_url = Some(s.to_string());
                installed = true;
            }
            continue;
        }
        if !trimmed.is_empty() {
            clean_lines.push(line.to_string());
        }
    }

    if auth_url.is_none() {
        auth_url = extract_netbird_login_url(stdout)
            .or_else(|| extract_netbird_login_url(stderr));
    }

    let ok = !needs_sudo_password && !bad_sudo_password && (active || auth_url.is_some() || installed);
    let output = if bad_sudo_password {
        "Incorrect sudo password — please check your sudo password and try again.".into()
    } else if needs_sudo_password {
        "Root permission required to install/configure NetBird. Enter your host sudo password (used strictly in memory via stdin) and click Run again.".into()
    } else if clean_lines.is_empty() {
        if active {
            format!(
                "NetBird is online{}",
                ip.as_deref()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default()
            )
        } else if let Some(ref u) = auth_url {
            format!("NetBird installed! Open {u} to authorize this peer.")
        } else {
            "NetBird setup completed.".into()
        }
    } else {
        clean_lines.join("\n")
    };

    let admin_console_url = management_url
        .as_deref()
        .map(|u| u.trim_end_matches('/').to_string())
        .unwrap_or_else(|| NETBIRD_ADMIN_CONSOLE_URL.into());

    SetupNetbirdResponse {
        ok,
        installed,
        active,
        ip,
        fqdn,
        management_url,
        auth_url,
        needs_sudo_password,
        admin_console_url,
        output,
        infra: None,
    }
}

async fn run_remote_netbird_setup(
    ssh_auth: &SshInstallAuth,
    target: &str,
    ssh_port: u16,
    req: &SetupNetbirdRequest,
) -> SetupNetbirdResponse {
    let admin_url = req
        .management_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| NETBIRD_ADMIN_CONSOLE_URL.into());

    let script = match build_linux_netbird_setup_script(req.management_url.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            return SetupNetbirdResponse {
                ok: false,
                installed: false,
                active: false,
                ip: None,
                fqdn: None,
                management_url: req.management_url.clone(),
                auth_url: None,
                needs_sudo_password: false,
                admin_console_url: admin_url,
                output: e,
                infra: None,
            };
        }
    };
    let target = match validate_ssh_target(target) {
        Ok(t) => t,
        Err(e) => {
            return SetupNetbirdResponse {
                ok: false,
                installed: false,
                active: false,
                ip: None,
                fqdn: None,
                management_url: req.management_url.clone(),
                auth_url: None,
                needs_sudo_password: false,
                admin_console_url: admin_url,
                output: e,
                infra: None,
            };
        }
    };
    let mut cmd = Command::new("ssh");
    ssh_auth.apply_common(&mut cmd, "-p", ssh_port);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("--")
        .arg(target)
        .arg(format!("bash -s <<'__AE_NB_EOF__'\n{script}\n__AE_NB_EOF__"));

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return SetupNetbirdResponse {
                ok: false,
                installed: false,
                active: false,
                ip: None,
                fqdn: None,
                management_url: req.management_url.clone(),
                auth_url: None,
                needs_sudo_password: false,
                admin_console_url: admin_url,
                output: format!("Failed to spawn ssh: {e}"),
                infra: None,
            };
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let sudo_line = req
            .sudo_password
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let key_line = req
            .setup_key
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let payload = format!("{sudo_line}\n{key_line}\n");
        let _ = stdin.write_all(payload.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    match tokio::time::timeout(std::time::Duration::from_secs(120), child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            parse_netbird_setup_output(&stdout, &stderr, req.management_url.as_deref())
        }
        Ok(Err(e)) => SetupNetbirdResponse {
            ok: false,
            installed: false,
            active: false,
            ip: None,
            fqdn: None,
            management_url: req.management_url.clone(),
            auth_url: None,
            needs_sudo_password: false,
            admin_console_url: admin_url,
            output: format!("SSH NetBird setup error: {e}"),
            infra: None,
        },
        Err(_) => SetupNetbirdResponse {
            ok: false,
            installed: false,
            active: false,
            ip: None,
            fqdn: None,
            management_url: req.management_url.clone(),
            auth_url: None,
            needs_sudo_password: false,
            admin_console_url: admin_url,
            output: "Timed out after 120s running NetBird setup over SSH.".into(),
            infra: None,
        },
    }
}

/// `POST /api/v1/local-infra/netbird/setup` — 1-Click NetBird install & mesh join on THIS PC (Linux/WSL/Windows).
pub async fn api_setup_local_netbird(
    State(state): State<AppState>,
    Json(req): Json<SetupNetbirdRequest>,
) -> Result<Json<SetupNetbirdResponse>, (StatusCode, Json<Value>)> {
    let is_wsl = std::fs::read_to_string("/proc/version")
        .map(|s| s.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false);
    let admin_url = req
        .management_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| NETBIRD_ADMIN_CONSOLE_URL.into());

    // Option 1: On WSL2, install the Windows NetBird desktop client via winget.exe when requested
    if req.install_windows_client && is_wsl {
        let winget = Command::new("winget.exe")
            .args([
                "install",
                "-e",
                "--id",
                "NetBird.NetBird",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ])
            .output()
            .await;
        let nb = detect_netbird_summary();
        let (ok, output) = match winget {
            Ok(out) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout).trim(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                (
                    out.status.success() || nb.installed,
                    if combined.trim().is_empty() {
                        "Triggered Windows NetBird installer via winget.".into()
                    } else {
                        combined.trim().to_string()
                    },
                )
            }
            Err(e) => (
                false,
                format!("Could not invoke winget.exe ({e}). Download from https://app.netbird.io/install"),
            ),
        };
        return Ok(Json(SetupNetbirdResponse {
            ok,
            installed: nb.installed || ok,
            active: nb.active,
            ip: nb.ip,
            fqdn: nb.fqdn,
            management_url: nb.management_url.or(req.management_url),
            auth_url: None,
            needs_sudo_password: false,
            admin_console_url: admin_url,
            output,
            infra: None,
        }));
    }

    // Option 2: Native Linux / WSL NetBird install + join via stdin secrets
    let script = build_linux_netbird_setup_script(req.management_url.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
    let mut cmd = Command::new("bash");
    cmd.args(["-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("Failed to spawn bash: {e}") })),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let sudo_line = req
            .sudo_password
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let key_line = req
            .setup_key
            .as_deref()
            .unwrap_or("")
            .replace(['\r', '\n'], "");
        let payload = format!("{sudo_line}\n{key_line}\n");
        let _ = stdin.write_all(payload.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let out = tokio::time::timeout(std::time::Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(json!({ "ok": false, "error": "Local NetBird setup timed out after 120s" })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("Local NetBird setup error: {e}") })),
            )
        })?;

    let mut res = parse_netbird_setup_output(
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
        req.management_url.as_deref(),
    );
    let summary = detect_netbird_summary();
    if summary.installed {
        res.installed = true;
    }
    if summary.active {
        res.active = true;
    }
    if res.ip.is_none() {
        res.ip = summary.ip;
    }
    if res.fqdn.is_none() {
        res.fqdn = summary.fqdn;
    }
    if res.management_url.is_none() {
        res.management_url = summary.management_url;
    }

    // Refresh local-pc Infra endpoints if local hosting is enabled
    let mut local_cfg = get_local_infra_config(&state);
    if local_cfg.enabled {
        let endpoints = detect_local_endpoints_with_tls(
            &local_cfg.bind_addr,
            local_cfg.public_url.as_deref(),
            state_tls_enabled(&state),
        );
        local_cfg.endpoints = endpoints.clone();
        local_cfg.updated_at = Utc::now();
        let _ = state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg);
        if let Ok(mut existing) = state.store.get_managed_infra("local-pc") {
            existing.endpoints = endpoints;
            existing.updated_at = Utc::now();
            let _ = state.store.update_managed_infra_if_exists(existing);
        }
    }

    Ok(Json(res))
}

/// `POST /api/v1/infras/{id}/netbird/setup` — 1-Click NetBird install & mesh join on a remote Station over SSH.
pub async fn api_setup_infra_netbird(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetupNetbirdRequest>,
) -> Result<Json<SetupNetbirdResponse>, (StatusCode, Json<Value>)> {
    let mut infra = state.store.get_managed_infra(&id).map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
    })?;

    if infra.mode == ManagedInfraMode::LocalHosted || infra.id == "local-pc" {
        return api_setup_local_netbird(State(state), Json(req)).await;
    }

    let ssh_target = infra
        .ssh_target
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            infra
                .metadata
                .get("ssh_target")
                .cloned()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "This Station does not have an ssh_target recorded. Connect or install it over SSH first."
                })),
            )
        })?;
    let ssh_port: u16 = infra
        .ssh_port
        .or_else(|| {
            infra
                .metadata
                .get("ssh_port")
                .and_then(|s| s.parse::<u16>().ok())
        })
        .unwrap_or(22);

    let mut ssh_auth = SshInstallAuth {
        effective_key_path: None,
        ephemeral_key_file: None,
        askpass_script: None,
        askpass_secret: None,
        password_mode: false,
        linked_secret_id: infra
            .ssh_secret_id
            .clone()
            .or_else(|| infra.metadata.get("ssh_secret_id").cloned()),
    };

    let explicit_secret_id = ssh_auth.linked_secret_id.as_deref();
    if let Some(pw) = req.ssh_password.as_deref().filter(|s| !s.is_empty()) {
        let askpass = crate::secrets::write_ephemeral_ssh_askpass(&state).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        ssh_auth.askpass_script = Some(askpass);
        ssh_auth.askpass_secret = Some(pw.to_string());
        ssh_auth.password_mode = true;
    } else if let Some((_name, pem)) =
        crate::secrets::resolve_ssh_key_for_target(&state, None, &ssh_target, explicit_secret_id)
            .await
    {
        if let Ok(key_path) = crate::secrets::write_ephemeral_ssh_key(&state, &pem) {
            ssh_auth.effective_key_path = Some(key_path.to_string_lossy().to_string());
            ssh_auth.ephemeral_key_file = Some(key_path);
        }
    }

    let mut res = run_remote_netbird_setup(&ssh_auth, &ssh_target, ssh_port, &req).await;
    drop(ssh_auth);

    let infra_port: u16 = infra
        .endpoint
        .rsplit(':')
        .next()
        .and_then(|s| s.split('/').next())
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8430);
    let preferred_conn = infra
        .metadata
        .get("preferred_connectivity")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "netbird".into());
    let nb_prio = if preferred_conn == "netbird" { 5 } else { 20 };

    if let Some(ref fqdn) = res.fqdn {
        let url = format!("http://{fqdn}:{infra_port}");
        if !infra.endpoints.iter().any(|e| e.url == url) {
            infra.endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url,
                priority: nb_prio,
            });
        }
    }
    if let Some(ref ip) = res.ip {
        let url = format!("http://{ip}:{infra_port}");
        if !infra.endpoints.iter().any(|e| e.url == url) {
            infra.endpoints.push(InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url,
                priority: nb_prio.saturating_add(2),
            });
        }
    }
    if res.active || res.auth_url.is_some() {
        infra.metadata.insert("netbird".into(), "true".into());
    }
    if let Some(ref mgmt) = res.management_url {
        infra
            .metadata
            .insert("netbird_management_url".into(), mgmt.clone());
    }

    if let Ok((_, info)) = probe_remote_infra_endpoints(
        &infra,
        None,
        std::time::Duration::from_secs(4),
    )
    .await
    {
        let raw_discovered: Vec<InfraEndpointCandidate> = info
            .get("endpoints")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let discovered = prune_virtual_bridge_candidates(filter_safe_probed_endpoints(
            &infra.endpoint,
            &infra.endpoints,
            raw_discovered,
        ));
        for ep in discovered {
            if !infra.endpoints.iter().any(|e| e.url == ep.url) {
                infra.endpoints.push(ep);
            }
        }
        if let Some(v) = extract_probed_version(&info) {
            infra.version = Some(v);
        }
        infra.health = HealthState::Healthy;
        infra.last_seen_at = Some(Utc::now());
    }
    infra.endpoints = prune_virtual_bridge_candidates(infra.endpoints);
    infra.endpoints.sort_by_key(|e| e.priority);
    infra.updated_at = Utc::now();

    if let Ok(Some((saved, _))) = state.store.update_managed_infra_if_exists(infra) {
        res.infra = Some(saved);
    }

    Ok(Json(res))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

    #[tokio::test]
    async fn ssh_askpass_outputs_env_secret_without_persisting_password_and_vault_key_resolves() {
        let dir = std::env::temp_dir().join(format!(
            "ae-ssh-auth-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = AppConfig {
            db_path: dir.join("ae.db"),
            credentials_dir: dir.join("creds"),
            workspaces_dir: dir.join("workspaces"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        // 1. Verify ephemeral askpass script prints the secret from env and never stores it on disk.
        let script = crate::secrets::write_ephemeral_ssh_askpass(&state).unwrap();
        let disk_contents = std::fs::read_to_string(&script).unwrap();
        assert!(!disk_contents.contains("super-secret-pw"));

        let out = Command::new(&script)
            .env("AE_SSH_ASKPASS_SECRET", "super-secret-pw!@#")
            .output()
            .await
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "super-secret-pw!@#\n");
        let _ = std::fs::remove_file(&script);

        // 2. Verify host-brokered SSH key linking & resolution by explicit secret ID.
        let fake_pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nFAKEKEYDATA\n-----END OPENSSH PRIVATE KEY-----";
        let saved = crate::secrets::save_host_broker_ssh_key(
            &state,
            "GPU Server Key",
            "ubuntu@192.168.1.50",
            Some("infra_gpu"),
            fake_pem,
        )
        .unwrap();
        let (resolved_name, resolved_pem) = crate::secrets::resolve_ssh_key_for_target(
            &state,
            None,
            "ubuntu@192.168.1.50",
            Some(&saved.id),
        )
        .await
        .expect("vault key resolves by ID");
        assert_eq!(resolved_name, "GPU Server Key");
        assert!(resolved_pem.contains("FAKEKEYDATA"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deleted_infra_cannot_be_resurrected_by_inflight_probe_or_remote_sync() {
        let dir = std::env::temp_dir().join(format!(
            "ae-infra-del-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = AppConfig {
            db_path: dir.join("ae.db"),
            credentials_dir: dir.join("creds"),
            workspaces_dir: dir.join("workspaces"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let now = Utc::now();
        let spec = ManagedInfraSpec {
            id: "infra_gpu_del".into(),
            name: "GPU Node".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://192.168.1.50:8430".into(),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.1.0".into()),
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: Some(now),
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        let (saved, _) = state.store.upsert_managed_infra(spec.clone()).unwrap();
        assert_eq!(state.store.list_managed_infras().unwrap().len(), 1);

        // Delete the infra -> records sync_tombstones and deletes from SQLite.
        state.store.delete_managed_infra(&saved.id).unwrap();
        assert!(state.store.list_managed_infras().unwrap().is_empty());

        // 1. In-flight background health probe finishing after delete MUST NOT resurrect it.
        let mut stale = saved.clone();
        stale.health = HealthState::Offline;
        let updated = state.store.update_managed_infra_if_exists(stale).unwrap();
        assert!(updated.is_none());
        assert!(state.store.list_managed_infras().unwrap().is_empty());

        // 2. Remote Google Drive / Git sync bundle containing the old infra MUST NOT resurrect it.
        let remote_bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![],
            managed_infras: vec![saved],
            extensions: vec![],
            tasks: vec![],
            notes: Default::default(),
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: Default::default(),
            exported_at: now,
        };
        crate::storage_sync::merge_remote_sync_bundle(&state, remote_bundle);
        assert!(state.store.list_managed_infras().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tailscale_setup_parser_extracts_auth_url_subnet_ip_and_sudo_prompt() {
        let auth_out = "Installing Tailscale...\nAE_TS_INSTALLED=1\nAE_TS_ROUTE=192.168.1.0/24\nTo authenticate, visit:\n\thttps://login.tailscale.com/a/abc123def456\nAE_TS_ACTIVE=0\n";
        let parsed = parse_tailscale_setup_output(auth_out, "");
        assert!(parsed.ok);
        assert!(parsed.installed);
        assert!(!parsed.active);
        assert_eq!(
            parsed.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/abc123def456")
        );
        assert_eq!(parsed.advertised_subnet.as_deref(), Some("192.168.1.0/24"));
        assert!(!parsed.needs_sudo_password);

        let active_out = "AE_TS_INSTALLED=1\nAE_TS_ACTIVE=1\nAE_TS_IP=100.64.0.42\nAE_TS_DNS=node01.tail000000.ts.net.\n";
        let parsed2 = parse_tailscale_setup_output(active_out, "");
        assert!(parsed2.ok);
        assert!(parsed2.active);
        assert_eq!(parsed2.ip.as_deref(), Some("100.64.0.42"));
        assert_eq!(
            parsed2.dns_name.as_deref(),
            Some("node01.tail000000.ts.net")
        );

        let sudo_out = "AE_NEEDS_SUDO_PASSWORD=1\n";
        let parsed3 = parse_tailscale_setup_output(sudo_out, "");
        assert!(!parsed3.ok);
        assert!(parsed3.needs_sudo_password);
    }

    #[test]
    fn netbird_status_parser_handles_json_and_plain_text() {
        let json_out = r#"{
            "management": { "url": "https://api.netbird.io:443", "connected": true },
            "netbirdIp": "100.88.14.9/16",
            "fqdn": "homelab.netbird.cloud."
        }"#;
        let parsed = parse_netbird_status_output(json_out);
        assert!(parsed.installed);
        assert!(parsed.active);
        assert_eq!(parsed.ip.as_deref(), Some("100.88.14.9"));
        assert_eq!(parsed.fqdn.as_deref(), Some("homelab.netbird.cloud"));
        assert_eq!(
            parsed.management_url.as_deref(),
            Some("https://api.netbird.io:443")
        );

        let txt_out = "Daemon version: 0.35.0\nManagement: Connected to https://nb.example.com:443\nSignal: Connected\nFQDN: gpu-box.netbird.selfhosted\nNetBird IP: 100.88.20.5/16\n";
        let parsed2 = parse_netbird_status_output(txt_out);
        assert!(parsed2.installed);
        assert!(parsed2.active);
        assert_eq!(parsed2.ip.as_deref(), Some("100.88.20.5"));
        assert_eq!(parsed2.fqdn.as_deref(), Some("gpu-box.netbird.selfhosted"));
        assert_eq!(
            parsed2.management_url.as_deref(),
            Some("https://nb.example.com:443")
        );
    }

    #[test]
    fn netbird_setup_parser_extracts_auth_url_ip_fqdn_and_sudo_prompt() {
        let auth_out = "Installing NetBird...\nAE_NB_INSTALLED=1\nPlease do the SSO login in your browser.\nIf your browser didn't open automatically, use this URL to log in:\n\nhttps://login.netbird.io/activate?user_code=ABCD-EFGH\nAE_NB_ACTIVE=0\n";
        let parsed = parse_netbird_setup_output(auth_out, "", None);
        assert!(parsed.ok);
        assert!(parsed.installed);
        assert!(!parsed.active);
        assert_eq!(
            parsed.auth_url.as_deref(),
            Some("https://login.netbird.io/activate?user_code=ABCD-EFGH")
        );
        assert!(!parsed.needs_sudo_password);

        let active_out = "AE_NB_INSTALLED=1\nAE_NB_ACTIVE=1\nAE_NB_IP=100.88.14.9/16\nAE_NB_FQDN=homelab.netbird.cloud.\nAE_NB_MGMT_URL=https://nb.example.com\n";
        let parsed2 = parse_netbird_setup_output(active_out, "", None);
        assert!(parsed2.ok);
        assert!(parsed2.active);
        assert_eq!(parsed2.ip.as_deref(), Some("100.88.14.9"));
        assert_eq!(parsed2.fqdn.as_deref(), Some("homelab.netbird.cloud"));
        assert_eq!(
            parsed2.management_url.as_deref(),
            Some("https://nb.example.com")
        );
        assert_eq!(parsed2.admin_console_url, "https://nb.example.com");

        let sudo_out = "AE_NEEDS_SUDO_PASSWORD=1\n";
        let parsed3 = parse_netbird_setup_output(sudo_out, "", None);
        assert!(!parsed3.ok);
        assert!(parsed3.needs_sudo_password);
    }

    #[test]
    fn tailscale_and_netbird_validators_block_shell_injection() {
        assert_eq!(
            validate_tailscale_custom_routes(Some("192.168.1.0/24, 10.0.0.0/8")).unwrap(),
            "192.168.1.0/24,10.0.0.0/8"
        );
        assert!(validate_tailscale_custom_routes(Some("192.168.1.0/24$(id)")).is_err());
        assert!(validate_tailscale_custom_routes(Some("192.168.1.0/24; rm -rf /")).is_err());
        assert!(validate_tailscale_custom_routes(Some("192.168.1.0/99")).is_err());

        assert_eq!(
            validate_netbird_management_url(Some("https://api.netbird.io:443/")).unwrap(),
            "https://api.netbird.io"
        );
        assert!(validate_netbird_management_url(Some("https://api.netbird.io$(whoami)")).is_err());
        assert!(validate_netbird_management_url(Some("https://api.netbird.io\"; id; \"")).is_err());
        assert!(validate_netbird_management_url(Some("javascript:alert(1)")).is_err());
    }

    #[test]
    fn ssh_target_validation_and_shell_single_quote_block_command_injection() {
        assert_eq!(shell_single_quote("abc").unwrap(), "'abc'");
        assert_eq!(shell_single_quote("a'b").unwrap(), "'a'\\''b'");
        assert!(shell_single_quote("a\nb").is_err());
        assert!(shell_single_quote("a\rb").is_err());
        assert!(shell_single_quote("a\0b").is_err());

        assert!(validate_ssh_target("devuser@192.168.1.50").is_ok());
        assert!(validate_ssh_target("root@node01.tail.ts.net").is_ok());
        assert!(validate_ssh_target("user@[::1]").is_ok());
        assert!(validate_ssh_target("-oProxyCommand=id").is_err());
        assert!(validate_ssh_target("user@-host").is_err());
        assert!(validate_ssh_target("user@host;id").is_err());
        assert!(validate_ssh_target("user@host $(id)").is_err());
        assert!(validate_ssh_target("").is_err());

        let oidc_with_quote = InfraOidcSettings {
            issuer_url: "https://accounts.google.com".into(),
            client_id: "id'$(whoami)".into(),
            audience: None,
            admin_groups: vec![],
            admin_subjects: vec![],
            admin_emails: vec![],
            allowed_subjects: vec![],
            allowed_emails: vec![],
            trusted_providers: vec![],
            allow_github_oauth: false,
        };
        let rendered = format_oidc_cli_args(Some(&oidc_with_quote)).unwrap();
        assert!(rendered.contains("--oidc-client-id 'id'\\''$(whoami)'"));

        let oidc_with_nl = InfraOidcSettings {
            issuer_url: "https://accounts.google.com\nid".into(),
            ..oidc_with_quote
        };
        assert!(format_oidc_cli_args(Some(&oidc_with_nl)).is_err());
    }

    #[tokio::test]
    async fn embedded_infra_v1_hides_allowlists_verifies_oidc_and_allowlists_power_actions() {
        let tmp = std::env::temp_dir().join(format!("ae-infra-r2-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let local_cfg = LocalHostInfraConfig {
            enabled: true,
            auth_mode: InfraAuthMode::Oidc,
            oidc: Some(InfraOidcSettings {
                issuer_url: "https://accounts.google.com".into(),
                client_id: "public-client-id".into(),
                audience: None,
                admin_groups: vec![],
                admin_subjects: vec!["secret-admin-sub".into()],
                admin_emails: vec!["admin@private.example".into()],
                allowed_subjects: vec!["secret-sub-123".into()],
                allowed_emails: vec!["owner@private.example".into()],
                trusted_providers: vec![],
                allow_github_oauth: false,
            }),
            ..LocalHostInfraConfig::default()
        };
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();

        // SRV-R2-C1: GET /infra/v1/info must NOT leak allowed_subjects or allowed_emails
        let info = infra_v1_info(State(state.clone())).await;
        let rendered = info.0.to_string();
        assert!(!rendered.contains("secret-sub-123"), "leaked allowed_subjects: {rendered}");
        assert!(!rendered.contains("owner@private.example"), "leaked allowed_emails: {rendered}");
        assert_eq!(info.0["oidc"]["issuer_url"], "https://accounts.google.com");
        assert_eq!(info.0["oidc"]["client_id"], "public-client-id");

        // SRV-R2-C1: Forged unsigned JWT (`alg=none`) must be rejected by check_local_infra_auth
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            "Bearer eyJhbGciOiJub25lIn0.eyJzdWIiOiJzZWNyZXQtc3ViLTEyMyIsImlzcyI6Imh0dHBzOi8vYWNjb3VudHMuZ29vZ2xlLmNvbSJ9."
                .parse()
                .unwrap(),
        );
        let err = check_local_infra_auth(&state, &headers).await.unwrap_err();
        assert_eq!(err.0, StatusCode::UNAUTHORIZED);

        // SRV-R2-M1: Unsupported / traversal power action rejected with 400
        let power_err = api_infra_power_action(
            State(state.clone()),
            AxumPath(("infra-1".into(), "../remote-config".into())),
        )
        .await
        .unwrap_err();
        assert_eq!(power_err.0, StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn resolve_infra_auth_token_prefers_oidc_over_stale_saved_infra_token() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-infra-oidc-pref-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Save an old/stale static token file under the infra id (e.g. expired JWT from pairing)
        save_infra_token(&state, "homelab-oidc", "stale-expired-jwt-token").unwrap();

        // Save a fresh OIDC account token in the linked Google setup profile vault
        let now = Utc::now();
        let mut profile = crate::account_sync::get_or_init_profile(&state);
        profile.linked_accounts.push(metrodeck_protocol::LinkedIdentityAccount {
            id: "acct-google-1".into(),
            provider: metrodeck_protocol::SyncIdentityProvider::Google,
            subject: "sub-123".into(),
            email: Some("owner@example.com".into()),
            display_name: "Owner".into(),
            avatar_url: None,
            is_primary: true,
            integration_id: None,
            oidc_issuer_url: Some("https://accounts.google.com".into()),
            oidc_client_id: None,
            linked_at: now,
            has_vault_token: true,
        });
        state
            .store
            .set_system_setting(crate::account_sync::PROFILE_SETTING_KEY, &profile)
            .unwrap();
        let acct_dir = vault_root_dir(&state).join("account-sync");
        std::fs::create_dir_all(&acct_dir).unwrap();
        std::fs::write(
            acct_dir.join("acct-google-1.json"),
            serde_json::to_string(&json!({
                "access_token": "fresh-access-tok",
                "id_token": "fresh-oidc-id-jwt",
                "saved_at": now.to_rfc3339(),
                "expires_in": 3600,
            }))
            .unwrap(),
        )
        .unwrap();

        let oidc_infra = ManagedInfraSpec {
            id: "homelab-oidc".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::ControlPlane,
            endpoint: "https://homelab.example.com:8430".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            health: metrodeck_protocol::HealthState::Healthy,
            has_credentials: true,
            strict_mode: false,
            version: None,
            drivers: vec![],
            tags: vec![],
            metadata: Default::default(),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            last_seen_at: None,
            created_at: now,
            updated_at: now,
        };

        assert_eq!(
            resolve_infra_auth_token(&state, &oidc_infra).as_deref(),
            Some("fresh-oidc-id-jwt"),
            "OIDC infra over HTTPS must prefer live OIDC ID token over stale per-infra token file"
        );
        assert_eq!(
            resolve_infra_auth_token_fresh(&state, &oidc_infra, false)
                .await
                .as_deref(),
            Some("fresh-oidc-id-jwt"),
            "async OIDC token resolver over HTTPS must prefer live OIDC ID token over stale per-infra token file"
        );

        // Security (SRV-R6-H1): Plaintext public/LAN HTTP OIDC endpoint MUST NOT receive OIDC tokens
        let mut plaintext_oidc_infra = oidc_infra.clone();
        plaintext_oidc_infra.endpoint = "http://192.168.77.95:8430".into();
        assert!(
            resolve_infra_auth_token(&state, &plaintext_oidc_infra).is_none(),
            "sync OIDC token resolver must refuse plaintext LAN http:// endpoint"
        );
        assert!(
            resolve_infra_auth_token_fresh(&state, &plaintext_oidc_infra, false)
                .await
                .is_none(),
            "async OIDC token resolver must refuse plaintext LAN http:// endpoint"
        );

        // PairingToken infra still uses its per-infra saved token
        let mut pairing_infra = oidc_infra.clone();
        pairing_infra.auth_mode = InfraAuthMode::PairingToken;
        assert_eq!(
            resolve_infra_auth_token(&state, &pairing_infra).as_deref(),
            Some("stale-expired-jwt-token")
        );

        // When the vaulted OIDC id_token is an expired JWT, fall back to a live verified client OIDC JWT
        use base64::Engine as _;
        let make_jwt = |exp: i64| -> String {
            let hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
            let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(format!(r#"{{"iss":"https://accounts.google.com","exp":{exp}}}"#));
            format!("{hdr}.{pay}.sig")
        };
        let expired_jwt = make_jwt(1_000_000);
        let fresh_jwt = make_jwt(chrono::Utc::now().timestamp() + 3600);
        assert!(crate::auth::jwt_is_expired(&expired_jwt));
        assert!(!crate::auth::jwt_is_expired(&fresh_jwt));

        std::fs::write(
            acct_dir.join("acct-google-1.json"),
            serde_json::to_vec(&serde_json::json!({
                "id_token": expired_jwt,
                "access_token": "expired-access",
            }))
            .unwrap(),
        )
        .unwrap();
        crate::auth::record_verified_oidc_jwt("https://accounts.google.com", &fresh_jwt);
        assert_eq!(
            resolve_infra_auth_token_fresh(&state, &oidc_infra, false)
                .await
                .as_deref(),
            Some(fresh_jwt.as_str()),
            "expired vaulted OIDC JWT must fall back to live verified client OIDC JWT"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn lan_endpoint_discovery_excludes_docker_and_libvirt_virtual_bridges_and_honors_tls() {
        let sample = "\
1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever
2: enp5s0    inet 192.168.77.95/24 brd 192.168.77.255 scope global dynamic enp5s0\\       valid_lft 80000sec preferred_lft 80000sec
3: virbr0    inet 192.168.122.1/24 brd 192.168.122.255 scope global virbr0\\       valid_lft forever preferred_lft forever
4: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\\       valid_lft forever preferred_lft forever
5: br-92a7bc10    inet 172.21.0.1/16 brd 172.21.255.255 scope global br-92a7bc10\\       valid_lft forever preferred_lft forever
6: tailscale0    inet 100.86.10.5/32 scope global tailscale0\\       valid_lft forever preferred_lft forever
7: veth8f3a1c@if12    inet 169.254.12.34/16 scope link veth8f3a1c\\       valid_lft forever preferred_lft forever
";
        let ips = parse_non_virtual_lan_ipv4s(sample);
        assert_eq!(ips, vec!["192.168.77.95".to_string(), "100.86.10.5".to_string()]);
        assert!(is_virtual_bridge_interface("docker0"));
        assert!(is_virtual_bridge_interface("br-ab12cd34"));
        assert!(is_virtual_bridge_interface("virbr0"));
        assert!(is_virtual_bridge_interface("veth1234"));
        assert!(!is_virtual_bridge_interface("enp5s0"));
        assert!(!is_virtual_bridge_interface("tailscale0"));
        assert!(is_likely_virtual_bridge_ip("172.17.0.1"));
        assert!(is_likely_virtual_bridge_ip("172.28.0.1"));
        assert!(is_likely_virtual_bridge_ip("192.168.122.1"));
        assert!(!is_likely_virtual_bridge_ip("192.168.77.95"));

        let https_eps = detect_local_endpoints_with_tls("0.0.0.0:8420", None, true);
        assert!(https_eps.iter().all(|e| e.url.starts_with("https://")));
        let http_eps = detect_local_endpoints_with_tls("0.0.0.0:8420", None, false);
        assert!(http_eps.iter().all(|e| e.url.starts_with("http://")));
    }

    #[tokio::test]
    async fn r6_connect_infra_rejects_metadata_urls_and_filter_blocks_cross_origin_endpoints() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-infra-r6-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Invalid/metadata req.endpoint MUST be rejected 400 (NOT persisted in Err fallback arm)
        for bad in [
            "http://169.254.169.254/latest/meta-data",
            "http://[fd00:ec2::254]/latest/meta-data",
            "file:///etc/passwd",
        ] {
            let res = api_connect_infra(
                State(state.clone()),
                Json(ConnectInfraRequest {
                    name: "BadNode".into(),
                    endpoint: bad.into(),
                    endpoints: vec![],
                    mode: None,
                    connectivity: None,
                    auth_mode: None,
                    auth_token: None,
                    use_account_oidc: false,
                    oidc: None,
                    allocation_mode: None,
                    tags: vec![],
                }),
            )
            .await;
            assert_eq!(res.unwrap_err().0, StatusCode::BAD_REQUEST);
        }
        assert!(
            state.store.list_managed_infras().unwrap().is_empty(),
            "rejected endpoints must not be persisted to SQLite"
        );

        // Invalid item in req.endpoints is also rejected
        let bad_cand_res = api_connect_infra(
            State(state.clone()),
            Json(ConnectInfraRequest {
                name: "BadCand".into(),
                endpoint: "https://homelab.example.com:8430".into(),
                endpoints: vec![InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: "http://169.254.169.254:80".into(),
                    priority: 5,
                }],
                mode: None,
                connectivity: None,
                auth_mode: None,
                auth_token: None,
                use_account_oidc: false,
                oidc: None,
                allocation_mode: None,
                tags: vec![],
            }),
        )
        .await;
        assert_eq!(bad_cand_res.unwrap_err().0, StatusCode::BAD_REQUEST);

        // filter_safe_probed_endpoints blocks cross-origin public, loopback, and metadata injections
        let discovered = vec![
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Public,
                url: "https://homelab.example.com:8430".into(),
                priority: 10,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Public,
                url: "https://attacker.evil.example:8430".into(),
                priority: 1,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Localhost,
                url: "http://127.0.0.1:8420".into(),
                priority: 2,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://169.254.169.254".into(),
                priority: 3,
            },
        ];
        let filtered =
            filter_safe_probed_endpoints("https://homelab.example.com:8430", &[], discovered);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].url, "https://homelab.example.com:8430");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn api_probe_infra_falls_back_across_endpoints_prunes_bridges_and_preserves_primary() {
        use axum::{routing::get, Json as AxumJson, Router};

        // Spin up a mock remote ae-infra on an ephemeral loopback port that advertises
        // polluted Docker/libvirt bridge IPs alongside a real Tailscale endpoint.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_port = listener.local_addr().unwrap().port();
        let live_url = format!("http://127.0.0.1:{live_port}");
        let live_url_for_handler = live_url.clone();

        let mock_app = Router::new()
            .route(
                "/infra/v1/info",
                get(move || {
                    let live = live_url_for_handler.clone();
                    async move {
                        AxumJson(json!({
                            "infra_id": "mock-homelab",
                            "version": "0.2.24",
                            "drivers": ["local", "tmux"],
                            "auth_mode": "disabled",
                            "endpoints": [
                                { "kind": "lan", "url": "http://192.168.77.95:8430", "priority": 10 },
                                { "kind": "lan", "url": "http://192.168.122.1:8430", "priority": 10 },
                                { "kind": "lan", "url": "http://172.17.0.1:8430", "priority": 10 },
                                { "kind": "lan", "url": "http://172.23.0.1:8430", "priority": 10 },
                                { "kind": "tailscale", "url": live, "priority": 20 }
                            ]
                        }))
                    }
                }),
            )
            .route(
                "/infra/v1/telemetry",
                get(|| async {
                    AxumJson(json!({
                        "cpu_cores": 8,
                        "cpu_usage_pct": 12.5,
                        "health": "healthy"
                    }))
                }),
            );
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let tmp = std::env::temp_dir().join(format!("mdt-probe-fb-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Primary endpoint is unreachable (port 1 on loopback -> instant ECONNREFUSED),
        // while `endpoints[]` contains the live fallback plus virtual bridge IPs.
        let now = Utc::now();
        let dead_primary = "http://127.0.0.1:1".to_string();
        let spec = ManagedInfraSpec {
            id: "homelab-multi-ep-test".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::ControlPlane,
            endpoint: dead_primary.clone(),
            endpoints: vec![
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: dead_primary.clone(),
                    priority: 10,
                },
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: "http://172.17.0.1:8430".into(),
                    priority: 10,
                },
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Tailscale,
                    url: live_url.clone(),
                    priority: 20,
                },
            ],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Offline,
            version: Some("0.1.0".into()),
            last_seen_at: None,
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(spec.clone()).unwrap();

        // Candidate collector must exclude virtual bridge URLs.
        let cands = collect_infra_probe_candidates(&spec);
        assert!(
            !cands.iter().any(|u| u.contains("172.17.0.1")),
            "virtual bridge IP must be excluded from probe candidates: {cands:?}"
        );

        let resp = api_probe_infra(State(state.clone()), AxumPath(spec.id.clone()))
            .await
            .expect("probe endpoint should return 200 JSON")
            .0;
        assert_eq!(resp["ok"], true, "fallback probe should succeed: {resp}");
        assert_eq!(resp["infra"]["health"], "healthy");
        assert_eq!(resp["infra"]["version"], "0.2.24");
        assert_eq!(resp["probed_endpoint"], live_url);
        assert_eq!(
            resp["infra"]["endpoint"], dead_primary,
            "fallback probe must NOT overwrite synced primary spec.endpoint"
        );
        assert!(
            resp["telemetry"].is_object(),
            "telemetry should be fetched from the winning fallback endpoint"
        );

        // Saved endpoints must have all virtual bridge IPs pruned!
        let saved = state.store.get_managed_infra(&spec.id).unwrap();
        assert!(
            !saved.endpoints.iter().any(|e| is_likely_virtual_bridge_url(&e.url)),
            "saved endpoints must not contain Docker/libvirt bridge IPs: {:?}",
            saved.endpoints
        );
        assert!(saved.endpoints.iter().any(|e| e.url == live_url));

        // Cached winner must be promoted to index 0 on subsequent calls.
        let cands_after = collect_infra_probe_candidates(&saved);
        assert_eq!(cands_after.first().map(String::as_str), Some(live_url.as_str()));

        // Background fast check must also succeed via the fallback endpoint.
        assert!(verify_infra_online_fast(&state, &saved).await);

        // Unreachable infra must return ok: false and health: offline.
        server_handle.abort();
        let mut dead_spec = saved.clone();
        dead_spec.id = "homelab-dead-test".into();
        dead_spec.endpoint = "http://127.0.0.1:1".into();
        dead_spec.endpoints = vec![InfraEndpointCandidate {
            kind: InfraEndpointKind::Lan,
            url: "http://127.0.0.1:1".into(),
            priority: 10,
        }];
        state.store.upsert_managed_infra(dead_spec.clone()).unwrap();
        let dead_resp = api_probe_infra(State(state.clone()), AxumPath(dead_spec.id.clone()))
            .await
            .expect("offline probe returns structured JSON")
            .0;
        assert_eq!(dead_resp["ok"], false);
        assert_eq!(dead_resp["infra"]["health"], "offline");
        assert!(dead_resp["probe_error"].as_str().is_some());

        clear_resolved_infra_endpoint(&spec.id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn api_probe_infra_attaches_oidc_token_to_winning_secure_endpoint_despite_plaintext_primary() {
        use axum::{http::HeaderMap as AxumHeaderMap, routing::get, Json as AxumJson, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let secure_port = listener.local_addr().unwrap().port();
        let secure_url = format!("http://127.0.0.1:{secure_port}");

        let mock_app = Router::new()
            .route(
                "/infra/v1/info",
                get(|| async {
                    AxumJson(json!({
                        "infra_id": "mock-oidc-homelab",
                        "version": "0.2.25",
                        "drivers": ["local"],
                        "auth_mode": "oidc"
                    }))
                }),
            )
            .route(
                "/infra/v1/telemetry",
                get(|headers: AxumHeaderMap| async move {
                    let auth = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer oidc-secure-route-token" {
                        (
                            StatusCode::OK,
                            AxumJson(json!({ "cpu_cores": 16, "health": "healthy" })),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            AxumJson(json!({ "error": "missing bearer" })),
                        )
                    }
                }),
            );
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let tmp = std::env::temp_dir().join(format!("mdt-oidc-probe-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Seed a live OIDC token in the account vault
        let now = Utc::now();
        let acct_dir = vault_root_dir(&state).join("account-sync");
        std::fs::create_dir_all(&acct_dir).unwrap();
        std::fs::write(
            acct_dir.join("acct-oidc-test.json"),
            serde_json::to_vec(&json!({
                "access_token": "oidc-access-test",
                "id_token": "oidc-secure-route-token",
                "saved_at": now.to_rfc3339(),
                "expires_in": 3600,
            }))
            .unwrap(),
        )
        .unwrap();
        let mut profile = crate::account_sync::get_or_init_profile(&state);
        profile.linked_accounts.push(metrodeck_protocol::LinkedIdentityAccount {
            id: "acct-oidc-test".into(),
            provider: SyncIdentityProvider::Google,
            subject: "sub-1".into(),
            email: Some("test@example.com".into()),
            display_name: "Test".into(),
            avatar_url: None,
            is_primary: true,
            integration_id: None,
            oidc_issuer_url: Some("https://accounts.google.com".into()),
            oidc_client_id: None,
            linked_at: now,
            has_vault_token: true,
        });
        state
            .store
            .set_system_setting(crate::account_sync::PROFILE_SETTING_KEY, &profile)
            .unwrap();

        // Primary spec.endpoint is unreachable (dead loopback port) while `endpoints[]` includes
        // a plaintext LAN candidate AND a live secure loopback route.
        let spec = ManagedInfraSpec {
            id: "homelab-oidc-secure-fallback".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::ControlPlane,
            endpoint: "http://127.0.0.1:1".into(),
            endpoints: vec![
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: "http://192.0.2.50:8430".into(),
                    priority: 10,
                },
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Tailscale,
                    url: secure_url.clone(),
                    priority: 20,
                },
            ],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: true,
            health: HealthState::Offline,
            version: None,
            last_seen_at: None,
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(spec.clone()).unwrap();

        // Direct token lookup on plaintext non-mesh HTTP MUST still fail closed (SRV-R6-H1),
        // while a secure HTTPS endpoint on the same spec succeeds even if spec.endpoint is plaintext!
        assert!(
            resolve_infra_auth_token_for_endpoint(&state, &spec, "http://192.0.2.50:8430").is_none(),
            "OIDC token must still be refused on plaintext non-mesh HTTP"
        );
        assert_eq!(
            resolve_infra_auth_token_for_endpoint(&state, &spec, "https://homelab.example.com:8430")
                .as_deref(),
            Some("oidc-secure-route-token"),
            "OIDC token must be allowed when targeting a secure HTTPS endpoint"
        );
        // Probing MUST select the live secure endpoint and attach the OIDC token to fetch telemetry!
        let resp = api_probe_infra(State(state.clone()), AxumPath(spec.id.clone()))
            .await
            .expect("probe should succeed")
            .0;
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["probed_endpoint"], secure_url);
        assert_eq!(resp["telemetry"]["cpu_cores"], 16);

        server_handle.abort();
        clear_resolved_infra_endpoint(&spec.id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_macos_ifconfig_and_windows_ipconfig_for_lan_and_tailscale_endpoints() {
        let macos_ifconfig = r#"
lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384
	inet 127.0.0.1 netmask 0xff000000
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
	inet6 fe80::1%en0 prefixlen 64
	inet 192.168.1.42 netmask 0xffffff00 broadcast 192.168.1.255
awdl0: flags=8943<UP,BROADCAST,RUNNING,PROMISC,SIMPLEX,MULTICAST> mtu 1500
	inet 169.254.10.20 netmask 0xffff0000
bridge100: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
	inet 192.168.64.1 netmask 0xffffff00
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280
	inet 100.77.12.34 --> 100.77.12.34 netmask 0xffffffff
"#;
        let mac_ips = parse_ifconfig_non_virtual_ipv4s(macos_ifconfig);
        assert_eq!(mac_ips, vec!["192.168.1.42", "100.77.12.34"]);

        let windows_ipconfig = r#"
Windows IP Configuration

Wireless LAN adapter Wi-Fi:
   Connection-specific DNS Suffix  . : home.lan
   IPv4 Address. . . . . . . . . . . : 192.168.1.55(Preferred)
   Subnet Mask . . . . . . . . . . . : 255.255.255.0
   Default Gateway . . . . . . . . . : 192.168.1.1

Unknown adapter Tailscale:
   Connection-specific DNS Suffix  . : tailnet.ts.net
   IPv4 Address. . . . . . . . . . . : 100.88.22.11
   Subnet Mask . . . . . . . . . . . : 255.192.0.0

Ethernet adapter vEthernet (WSL (Hyper-V firewall)):
   IPv4 Address. . . . . . . . . . . : 172.25.160.1
   Subnet Mask . . . . . . . . . . . : 255.255.240.0
"#;
        let win_ips = parse_ipconfig_non_virtual_ipv4s(windows_ipconfig);
        assert_eq!(win_ips, vec!["192.168.1.55", "100.88.22.11"]);

        assert!(is_tailscale_cgnat_ipv4("100.77.12.34"));
        assert!(is_tailscale_cgnat_ipv4("100.64.0.1"));
        assert!(!is_tailscale_cgnat_ipv4("100.100.100.200"));
        assert!(!is_tailscale_cgnat_ipv4("100.1.2.3"));
        assert!(!is_tailscale_cgnat_ipv4("192.168.1.55"));
    }

    #[test]
    fn upsert_local_hosted_skips_and_tombstones_duplicate_peer_when_explicit_homelab_exists() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-homelab-dedup-{}",
            uuid::Uuid::new_v4()
        ));
        let mut app_cfg = crate::state::AppConfig::default();
        app_cfg.credentials_dir = tmp.join("creds");
        app_cfg.workspaces_dir = tmp.join("ws");
        app_cfg.enable_local_agent_exec = false;
        let state = AppState::new(app_cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = Utc::now();
        let machine_id = get_or_create_local_machine_infra_id(&state);

        // 1. Seed an explicit ControlPlane "Homelab" infra matching this host's public URL on :8430
        let homelab = ManagedInfraSpec {
            id: "homelab-5ee2ef81".into(),
            name: "Homelab".into(),
            mode: ManagedInfraMode::ControlPlane,
            endpoint: "https://homelab.example.com:8430".into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Public,
                url: "https://homelab.example.com:8430".into(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into(), "tmux".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.2.27".into()),
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(homelab).unwrap();

        // 2. Seed a pre-existing stale duplicate auto-hosted peer record (`host-labhost-...`)
        let mut stale_meta = std::collections::BTreeMap::new();
        stale_meta.insert("auto_hosted_peer".into(), "true".into());
        let stale_dup = ManagedInfraSpec {
            id: machine_id.clone(),
            name: "labhost".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "https://homelab.example.com:8420".into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Public,
                url: "https://homelab.example.com:8420".into(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into(), "tmux".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.2.27".into()),
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec!["desktop".into(), "auto_peer".into()],
            metadata: stale_meta,
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(stale_dup).unwrap();

        let local_cfg = LocalHostInfraConfig {
            enabled: true,
            auth_mode: InfraAuthMode::Oidc,
            public_url: Some("https://homelab.example.com:8420".into()),
            ..LocalHostInfraConfig::default()
        };

        // 3. Reconciling local hosted infra records MUST delete & tombstone the duplicate peer,
        //    never recreate it, and advertise `daemon_endpoint` on the explicit Homelab record.
        let _ = upsert_local_hosted_infra_records(&state, &local_cfg);
        assert!(
            state.store.get_managed_infra(&machine_id).is_err(),
            "stale duplicate auto_hosted_peer record must be deleted when explicit Homelab exists"
        );
        let tombstones = state
            .store
            .get_system_setting::<std::collections::BTreeMap<String, chrono::DateTime<Utc>>>(
                "sync_tombstones",
            )
            .unwrap()
            .unwrap_or_default();
        assert!(
            tombstones.contains_key(&machine_id),
            "deleted duplicate peer must be tombstoned so Mac/PC/cloud sync prune it"
        );
        let updated_homelab = state.store.get_managed_infra("homelab-5ee2ef81").unwrap();
        assert_eq!(updated_homelab.name, "Homelab");
        assert_eq!(
            updated_homelab
                .metadata
                .get("daemon_endpoint")
                .map(String::as_str),
            Some("https://homelab.example.com:8420")
        );

        // 4. Subsequent runs remain idempotent and never recreate the duplicate peer.
        let _ = upsert_local_hosted_infra_records(&state, &local_cfg);
        assert!(state.store.get_managed_infra(&machine_id).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn explicit_self_daemon_endpoints_upgrade_plaintext_lan_to_tailscale_and_publish_all_routes() {
        let now = Utc::now();
        let mut homelab = ManagedInfraSpec {
            id: "homelab-5ee2ef81".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://192.168.77.95:8430".into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://192.168.77.95:8430".into(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: Default::default(),
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: std::collections::BTreeMap::from([(
                "daemon_endpoint".into(),
                "http://192.168.77.95:8420".into(),
            )]),
            created_at: now,
            updated_at: now,
        };

        let shareable = vec![
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://192.168.77.95:8420".into(),
                priority: 10,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "http://labhost.tailabc123.ts.net:8420".into(),
                priority: 20,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "http://100.86.10.5:8420".into(),
                priority: 22,
            },
        ];

        assert!(merge_explicit_self_daemon_endpoints(
            &mut homelab,
            &shareable,
            "http://labhost.tailabc123.ts.net:8420",
        ));
        assert_eq!(
            homelab.metadata.get("daemon_endpoint").map(String::as_str),
            Some("http://labhost.tailabc123.ts.net:8420")
        );
        assert_eq!(
            homelab.metadata.get("daemon_endpoints").map(String::as_str),
            Some(
                "http://labhost.tailabc123.ts.net:8420,http://100.86.10.5:8420,http://192.168.77.95:8420"
            )
        );
        // Second call is idempotent
        assert!(!merge_explicit_self_daemon_endpoints(
            &mut homelab,
            &shareable,
            "http://labhost.tailabc123.ts.net:8420",
        ));

        // Explicit self record version is also kept in sync with the running daemon binary.
        homelab.version = Some("0.1.0".into());
        assert!(sync_explicit_self_version(&mut homelab));
        assert_eq!(homelab.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(!sync_explicit_self_version(&mut homelab));
    }

    #[tokio::test]
    async fn verify_infra_online_fast_refreshes_stale_remote_version_while_healthy() {
        use axum::{routing::get, Json as AxumJson, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}");

        let mock_app = Router::new().route(
            "/infra/v1/info",
            get(|| async {
                AxumJson(json!({
                    "ok": true,
                    "version": "v0.2.33",
                    "drivers": ["local", "tmux"],
                }))
            }),
        );
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let tmp = std::env::temp_dir().join(format!("mdt-ver-sync-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = Utc::now();
        let spec = ManagedInfraSpec {
            id: "infra-remote-homelab".into(),
            name: "Homelab".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: url.clone(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: url.clone(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: Default::default(),
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.1.0".into()),
            last_seen_at: Some(now - chrono::Duration::hours(2)),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now - chrono::Duration::days(10),
            updated_at: now - chrono::Duration::hours(2),
        };
        let (saved_initial, _) = state.store.upsert_managed_infra(spec).unwrap();
        let seq_before = state.store.latest_seq().unwrap_or(0);

        // Remote host is already Healthy, so health does not change — version MUST still update!
        assert!(verify_infra_online_fast(&state, &saved_initial).await);

        let updated = state.store.get_managed_infra("infra-remote-homelab").unwrap();
        assert_eq!(updated.version.as_deref(), Some("0.2.33"));
        assert_eq!(updated.health, HealthState::Healthy);

        // No spurious `infra.health_changed` event should have been emitted.
        let (events, _, _) = state.store.list_events_after(seq_before, 50).unwrap();
        assert!(
            !events.iter().any(|e| e.event_type == "infra.health_changed"),
            "unexpected health_changed event when only version updated"
        );

        // Cloud sync with a stale 0.1.0 bundle (older last_seen_at) must NOT overwrite live 0.2.33,
        // while a fresher cloud bundle with 0.2.34 MUST propagate.
        let mut stale_remote = updated.clone();
        stale_remote.version = Some("0.1.0".into());
        stale_remote.last_seen_at = Some(now - chrono::Duration::hours(1));
        stale_remote.updated_at = Utc::now() + chrono::Duration::seconds(5);
        stale_remote.tags.push("stale-tag".into());
        let _ = crate::storage_sync::merge_cloud_peer_state(
            &state,
            vec![stale_remote],
            vec![],
            Default::default(),
        );
        let after_stale = state.store.get_managed_infra("infra-remote-homelab").unwrap();
        assert_eq!(after_stale.version.as_deref(), Some("0.2.33"));

        let mut newer_remote = after_stale.clone();
        newer_remote.version = Some("0.2.34".into());
        newer_remote.last_seen_at = Some(Utc::now() + chrono::Duration::seconds(20));
        newer_remote.updated_at = Utc::now() + chrono::Duration::seconds(20);
        let (merged_count, _) = crate::storage_sync::merge_cloud_peer_state(
            &state,
            vec![newer_remote],
            vec![],
            Default::default(),
        );
        assert_eq!(merged_count, 1);
        let after_newer = state.store.get_managed_infra("infra-remote-homelab").unwrap();
        assert_eq!(after_newer.version.as_deref(), Some("0.2.34"));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upsert_local_hosted_infra_records_skips_noop_events() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-infra-noop-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let mut local_cfg = get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = InfraAuthMode::Oidc;
        local_cfg.public_url = Some("https://box.example.ts.net".into());
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();

        // First call creates the records and emits `infra.managed_upserted`.
        let _ = upsert_local_hosted_infra_records(&state, &local_cfg);
        let seq_after_first = state.store.latest_seq().unwrap();
        assert!(seq_after_first > 0);

        // Second identical call (only `last_seen_at` / `updated_at` ticks) must NOT write
        // duplicate `infra.managed_upserted` events.
        let _ = upsert_local_hosted_infra_records(&state, &local_cfg);
        let seq_after_second = state.store.latest_seq().unwrap();
        assert_eq!(
            seq_after_second, seq_after_first,
            "no-op local infra heartbeat must not spam infra.managed_upserted events"
        );

        // Changing a meaningful field (public_url) must emit an update again.
        local_cfg.public_url = Some("https://box-v2.example.ts.net".into());
        let _ = upsert_local_hosted_infra_records(&state, &local_cfg);
        let seq_after_change = state.store.latest_seq().unwrap();
        assert!(
            seq_after_change > seq_after_second,
            "material endpoint change must upsert and emit infra.managed_upserted"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn sample_peer_infra(id: &str, endpoint: &str) -> ManagedInfraSpec {
        let now = Utc::now();
        ManagedInfraSpec {
            id: id.into(),
            name: "Homelab".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: endpoint.into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Localhost,
                url: endpoint.into(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: Default::default(),
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn trigger_infra_update_falls_back_to_legacy_peer_daemon_system_update() {
        use axum::{routing::post as axum_post, Json as AxumJson, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let apply_calls = Arc::new(AtomicUsize::new(0));
        let apply_calls_clone = apply_calls.clone();

        // Simulate a legacy headless Homelab `metrodeck-daemon` (e.g. v0.2.x / v0.3.0)
        // that does NOT expose `/infra/v1/update` (404), only `/api/v1/system/update/*`.
        let legacy_peer = Router::new()
            .route(
                "/api/v1/system/update/check",
                axum_post(|| async {
                    AxumJson(json!({
                        "ok": true,
                        "check": {
                            "current_version": "0.2.21",
                            "available_version": "0.3.0",
                            "update_available": true,
                            "restart_required": false,
                            "status_message": "Update v0.3.0 available"
                        },
                        "job": { "state": "idle" }
                    }))
                }),
            )
            .route(
                "/api/v1/system/update/apply",
                axum_post(move |AxumJson(body): AxumJson<Value>| {
                    let calls = apply_calls_clone.clone();
                    async move {
                        assert_eq!(body.get("auto_restart").and_then(Value::as_bool), Some(true));
                        calls.fetch_add(1, Ordering::SeqCst);
                        AxumJson(json!({
                            "ok": true,
                            "started": true,
                            "job": { "state": "checking", "message": "Starting update…" }
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, legacy_peer).await;
        });

        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-update-legacy-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let peer_url = format!("http://{addr}");
        let peer_spec = sample_peer_infra("homelab-legacy", &peer_url);
        state.store.upsert_managed_infra(peer_spec).unwrap();

        // 1. Dry-run should check peer daemon without triggering apply.
        let dry_res = api_trigger_infra_update(
            State(state.clone()),
            AxumPath("homelab-legacy".to_string()),
            Some(Json(TriggerInfraUpdateRequest {
                auto_restart: true,
                dry_run: true,
                ..Default::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(dry_res.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            dry_res.get("method").and_then(Value::as_str),
            Some("peer_daemon_update")
        );
        assert_eq!(
            dry_res.pointer("/result/status").and_then(Value::as_str),
            Some("update_available")
        );
        assert_eq!(apply_calls.load(Ordering::SeqCst), 0);

        // 2. Live update should trigger `/api/v1/system/update/apply` with `auto_restart: true`.
        let apply_res = api_trigger_infra_update(
            State(state.clone()),
            AxumPath("homelab-legacy".to_string()),
            Some(Json(TriggerInfraUpdateRequest {
                auto_restart: true,
                dry_run: false,
                ..Default::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(apply_res.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            apply_res.get("method").and_then(Value::as_str),
            Some("peer_daemon_update")
        );
        assert_eq!(
            apply_res.pointer("/result/status").and_then(Value::as_str),
            Some("updating_restarting")
        );
        assert_eq!(
            apply_res.pointer("/result/updated").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            apply_res
                .pointer("/result/target_version")
                .and_then(Value::as_str),
            Some("0.3.0")
        );
        assert_eq!(apply_calls.load(Ordering::SeqCst), 1);

        // 3. Also verify fallback via `metadata.daemon_endpoint` when primary endpoint is unreachable.
        let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);
        let mut split_port_spec =
            sample_peer_infra("homelab-split-port", &format!("http://{dead_addr}"));
        split_port_spec
            .metadata
            .insert("daemon_endpoint".into(), peer_url);
        state.store.upsert_managed_infra(split_port_spec).unwrap();
        let split_res = api_trigger_infra_update(
            State(state),
            AxumPath("homelab-split-port".to_string()),
            Some(Json(TriggerInfraUpdateRequest {
                auto_restart: true,
                dry_run: true,
                ..Default::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(split_res.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            split_res.get("method").and_then(Value::as_str),
            Some("peer_daemon_update")
        );

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn trigger_infra_update_calls_embedded_infra_v1_update_on_peer_daemon() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-peer-update-embedded-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let peer_cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("peer-creds"),
            workspaces_dir: tmp.join("peer-ws"),
            db_path: tmp.join("peer.db"),
            auth_mode: InfraAuthMode::Disabled,
            ..crate::state::AppConfig::default()
        };
        let peer_state = AppState::new(peer_cfg, metrodeck_store::Store::open_in_memory().unwrap());
        // Force peer updater into offline branch mode so test never relies on live GitHub API.
        let mut peer_upd_cfg = crate::updater::load_update_config(&peer_state);
        peer_upd_cfg.channel = "branch".to_string();
        peer_state
            .store
            .set_system_setting("system.updater_config", &peer_upd_cfg)
            .unwrap();

        let peer_app = crate::build_router(peer_state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                peer_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let local_cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("local-creds"),
            workspaces_dir: tmp.join("local-ws"),
            db_path: tmp.join("local.db"),
            ..crate::state::AppConfig::default()
        };
        let local_state =
            AppState::new(local_cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let peer_url = format!("http://{addr}");
        let peer_spec = sample_peer_infra("homelab-peer", &peer_url);
        local_state.store.upsert_managed_infra(peer_spec).unwrap();

        let res = api_trigger_infra_update(
            State(local_state),
            AxumPath("homelab-peer".to_string()),
            Some(Json(TriggerInfraUpdateRequest {
                auto_restart: true,
                dry_run: true,
                ..Default::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(res.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            res.get("method").and_then(Value::as_str),
            Some("http_self_update")
        );
        assert_eq!(
            res.pointer("/result/current_version")
                .and_then(Value::as_str),
            Some(crate::updater::DAEMON_VERSION)
        );

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn embedded_infra_v1_update_requires_daemon_auth_for_remote_peers() {
        use axum::body::Body;
        use axum::extract::ConnectInfo;
        use axum::http::{header, Request};
        use tower::ServiceExt;

        let tmp = std::env::temp_dir().join(format!(
            "ae-infra-v1-update-auth-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::PairingToken,
            pairing_token: Some("super-secret-peer-token".to_string()),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let app = crate::build_router(state);
        let remote_peer: std::net::SocketAddr = "100.64.0.22:54321".parse().unwrap();

        let mut req = Request::builder()
            .method("POST")
            .uri("/infra/v1/update")
            .header(header::HOST, "100.64.0.11:8420")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"dry_run":true}"#))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(remote_peer));

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "POST /infra/v1/update must reject unauthenticated non-loopback requests"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn headless_standalone_daemon_advertises_host_node_and_serves_telemetry_without_ui_toggle()
    {
        let tmp = std::env::temp_dir().join(format!(
            "ae-headless-standalone-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            bind_addr: "0.0.0.0:8420".to_string(),
            auth_mode: InfraAuthMode::Disabled,
            headless: true,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let info = infra_v1_info(State(state.clone())).await.0;
        assert_eq!(
            info.get("service").and_then(Value::as_str),
            Some("metrodeck-daemon")
        );
        assert_eq!(info.get("headless").and_then(Value::as_bool), Some(true));
        assert_eq!(info.get("mode").and_then(Value::as_str), Some("host_node"));
        assert_eq!(info.get("enabled").and_then(Value::as_bool), Some(true));

        let telemetry = infra_v1_telemetry(State(state), HeaderMap::new())
            .await
            .expect("headless standalone daemon must serve /infra/v1/telemetry without Desktop UI toggle")
            .0;
        assert_eq!(telemetry.get("ok").and_then(Value::as_bool), Some(true));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn infra_v1_info_advertises_daemon_oidc_auth_mode_even_without_headless_flag() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-info-daemon-oidc-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            auth_mode: InfraAuthMode::Oidc,
            headless: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let info = infra_v1_info(State(state)).await.0;
        assert_eq!(
            info.get("auth_mode").and_then(Value::as_str),
            Some("oidc"),
            "/infra/v1/info must advertise daemon OIDC auth mode even when local_infra defaults to disabled"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn probe_never_downgrades_oidc_auth_mode_and_heals_downgraded_oidc_spec() {
        use axum::{routing::get as axum_get, Json as AxumJson, Router};

        let mock_legacy_homelab = Router::new().route(
            "/infra/v1/info",
            axum_get(|| async {
                AxumJson(json!({
                    "ok": true,
                    "mode": "local_hosted",
                    "auth_mode": "disabled",
                    "version": "0.3.0",
                    "drivers": ["local", "tmux"]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_legacy_homelab).await;
        });

        let tmp = std::env::temp_dir().join(format!(
            "ae-probe-no-downgrade-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let peer_url = format!("http://{addr}");

        // 1. Explicit OIDC spec must not be downgraded to `disabled` by legacy `/infra/v1/info`.
        let mut oidc_spec = sample_peer_infra("homelab-oidc-keep", &peer_url);
        oidc_spec.auth_mode = InfraAuthMode::Oidc;
        oidc_spec.oidc = Some(InfraOidcSettings {
            issuer_url: "https://accounts.google.com".into(),
            client_id: "test-client".into(),
            ..Default::default()
        });
        state.store.upsert_managed_infra(oidc_spec).unwrap();

        let _ = api_probe_infra(
            State(state.clone()),
            AxumPath("homelab-oidc-keep".to_string()),
        )
        .await
        .unwrap();
        let kept = state.store.get_managed_infra("homelab-oidc-keep").unwrap();
        assert_eq!(kept.auth_mode, InfraAuthMode::Oidc);

        // 2. Previously downgraded spec (`auth_mode: Disabled` + `oidc: Some(...)`) must auto-heal to `Oidc`.
        let mut downgraded_spec = sample_peer_infra("homelab-oidc-heal", &peer_url);
        downgraded_spec.auth_mode = InfraAuthMode::Disabled;
        downgraded_spec.oidc = Some(InfraOidcSettings {
            issuer_url: "https://accounts.google.com".into(),
            client_id: "test-client".into(),
            ..Default::default()
        });
        state.store.upsert_managed_infra(downgraded_spec).unwrap();

        let _ = api_probe_infra(
            State(state.clone()),
            AxumPath("homelab-oidc-heal".to_string()),
        )
        .await
        .unwrap();
        let healed = state.store.get_managed_infra("homelab-oidc-heal").unwrap();
        assert_eq!(healed.auth_mode, InfraAuthMode::Oidc);

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn trigger_infra_update_uses_daemon_auth_mode_and_skips_plaintext_lan_for_oidc() {
        use axum::{routing::post as axum_post, Json as AxumJson, Router};

        let expected_token = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ1c2VyLTEiLCJleHAiOjQxMDI0NDQ4MDB9.sig";
        let expected_hdr = format!("Bearer {expected_token}");
        let authed_peer = Router::new().route(
            "/api/v1/system/update/check",
            axum_post(move |headers: HeaderMap| {
                let want = expected_hdr.clone();
                async move {
                    let got = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if got != want {
                        return (
                            StatusCode::UNAUTHORIZED,
                            AxumJson(json!({
                                "ok": false,
                                "error": "missing Authorization: Bearer token (or ?token=)"
                            })),
                        );
                    }
                    (
                        StatusCode::OK,
                        AxumJson(json!({
                            "ok": true,
                            "check": {
                                "current_version": "0.3.0",
                                "available_version": "0.3.1",
                                "update_available": true,
                                "restart_required": false,
                                "status_message": "Update v0.3.1 available"
                            },
                            "job": { "state": "idle" }
                        })),
                    )
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, authed_peer).await;
        });

        let tmp = std::env::temp_dir().join(format!(
            "ae-update-oidc-routing-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. Plaintext LAN-only OIDC spec must fail closed with an explicit transport message
        //    rather than sending an unauthenticated request.
        let mut plaintext_only = sample_peer_infra("homelab-oidc-lan-only", "http://192.0.2.50:8420");
        plaintext_only.auth_mode = InfraAuthMode::Disabled;
        plaintext_only
            .metadata
            .insert("daemon_auth_mode".into(), "oidc".into());
        state.store.upsert_managed_infra(plaintext_only).unwrap();
        let lan_res = api_trigger_infra_update(
            State(state.clone()),
            AxumPath("homelab-oidc-lan-only".to_string()),
            Some(Json(TriggerInfraUpdateRequest {
                auto_restart: true,
                dry_run: true,
                ..Default::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(lan_res.get("ok").and_then(Value::as_bool), Some(false));
        assert!(
            lan_res
                .pointer("/result/message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("plaintext HTTP"),
            "expected explicit plaintext HTTP OIDC refusal, got {lan_res}"
        );

        // Seed a fresh vaulted Google OIDC ID token in the local Setup Account profile
        // (matching how real Desktop local Core stores same-account OIDC credentials).
        let now = Utc::now();
        let mut profile = crate::account_sync::get_or_init_profile(&state);
        profile.linked_accounts.push(metrodeck_protocol::LinkedIdentityAccount {
            id: "acct-google-update-test".into(),
            provider: metrodeck_protocol::SyncIdentityProvider::Google,
            subject: "user-1".into(),
            email: Some("owner@example.com".into()),
            display_name: "Owner".into(),
            avatar_url: None,
            is_primary: true,
            integration_id: None,
            oidc_issuer_url: Some("https://accounts.google.com".into()),
            oidc_client_id: None,
            linked_at: now,
            has_vault_token: true,
        });
        state
            .store
            .set_system_setting(crate::account_sync::PROFILE_SETTING_KEY, &profile)
            .unwrap();
        let acct_dir = vault_root_dir(&state).join("account-sync");
        std::fs::create_dir_all(&acct_dir).unwrap();
        std::fs::write(
            acct_dir.join("acct-google-update-test.json"),
            serde_json::to_string(&json!({
                "access_token": "fresh-access-tok",
                "id_token": expected_token,
                "saved_at": now.to_rfc3339(),
            }))
            .unwrap(),
        )
        .unwrap();

        // 2. Primary endpoint is plaintext LAN HTTP (which must NOT receive OIDC tokens),
        //    while `daemon_endpoint` is loopback (secure OIDC transport), and `auth_mode` was
        //    downgraded to `Disabled` while `daemon_auth_mode = "oidc"` is set.
        let secure_url = format!("http://{addr}");
        let mut spec = sample_peer_infra("homelab-oidc-update", "http://192.0.2.50:8420");
        spec.auth_mode = InfraAuthMode::Disabled;
        spec.metadata
            .insert("daemon_auth_mode".into(), "oidc".into());
        spec.metadata
            .insert("daemon_endpoint".into(), secure_url);
        state.store.upsert_managed_infra(spec).unwrap();

        let res = api_trigger_infra_update(
            State(state),
            AxumPath("homelab-oidc-update".to_string()),
            Some(Json(TriggerInfraUpdateRequest {
                auto_restart: true,
                dry_run: true,
                ..Default::default()
            })),
        )
        .await
        .unwrap()
        .0;

        assert_eq!(
            res.get("ok").and_then(Value::as_bool),
            Some(true),
            "expected successful OIDC peer update via secure daemon_endpoint, got {res}"
        );
        assert_eq!(
            res.get("method").and_then(Value::as_str),
            Some("peer_daemon_update")
        );
        assert_eq!(
            res.pointer("/result/status").and_then(Value::as_str),
            Some("update_available")
        );

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cross_platform_telemetry_parsers_compute_accurate_values() {
        // Windows GetSystemTimes delta: kernel includes idle
        let pct = compute_win_cpu_pct((1000, 2000, 500), (1500, 2900, 600));
        // kernel_delta = 900, user_delta = 100 -> total = 1000, idle_delta = 500 -> busy = 500 -> 50.0%
        assert_eq!(pct, Some(50.0));
        assert_eq!(compute_win_cpu_pct((100, 200, 300), (100, 200, 300)), None);

        // macOS vm_stat parser (16384-byte Apple Silicon pages)
        let vm_stat = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                               10000.
Pages active:                             65536.
Pages inactive:                           20000.
Pages wired down:                         32768.
Pages occupied by compressor:             32768.
";
        // (65536 + 32768 + 32768) * 16384 / (1024 * 1024) = 131072 / 64 = 2048 MB
        assert_eq!(parse_macos_vm_stat_used_mb(vm_stat), Some(2048));

        // macOS vm.loadavg parser
        assert_eq!(parse_macos_loadavg_pct("{ 4.00 3.50 3.10 }", 8.0), Some(50.0));
        assert_eq!(parse_macos_loadavg_pct("{ 16.00 12.00 10.00 }", 8.0), Some(100.0));

        // POSIX df -k / parser
        let df_out = "\
Filesystem     1024-blocks      Used Available Capacity Mounted on
/dev/disk3s1s1   524288000 262144000 262144000      50% /
";
        assert_eq!(parse_df_k_output(df_out), (Some(250.0), Some(500.0)));
    }

    #[test]
    fn consolidate_duplicate_managed_infras_merges_192_into_homelab_and_rewrites_bindings() {
        assert!(is_raw_ip_or_url_name("192"));
        assert!(is_raw_ip_or_url_name("192-tailscale"));
        assert!(is_raw_ip_or_url_name("192.168.77.95"));
        assert!(!is_raw_ip_or_url_name("homelab"));

        let tmp = std::env::temp_dir().join(format!(
            "mdt-consolidate-infra-{}",
            uuid::Uuid::new_v4()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();

        let dup_192 = ManagedInfraSpec {
            id: "infra-192-legacy".into(),
            name: "192".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://192.168.77.95:8420".into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://192.168.77.95:8420".into(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.3.5".into()),
            last_seen_at: Some(now),
            setup_state: Some(InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: Some(now),
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        let homelab = ManagedInfraSpec {
            id: "host-homelab-abc123".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://100.86.10.5:8420".into(),
            endpoints: vec![
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Tailscale,
                    url: "http://100.86.10.5:8420".into(),
                    priority: 5,
                },
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: "http://192.168.77.95:8420".into(),
                    priority: 20,
                },
            ],
            ..dup_192.clone()
        };

        state.store.upsert_managed_infra(dup_192).unwrap();
        state.store.upsert_managed_infra(homelab).unwrap();

        let proj = metrodeck_protocol::Project {
            id: "proj-test".into(),
            name: "Test".into(),
            description: String::new(),
            category: String::new(),
            status: Default::default(),
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: Some("infra-192-legacy".into()),
            infra_bindings: vec![metrodeck_protocol::ProjectInfraBinding {
                infra_id: "infra-192-legacy".into(),
                label: Some("192".into()),
                workspace_path: None,
                allocation_mode: None,
                tags: vec![],
            }],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.create_project(proj).unwrap();

        let count = consolidate_duplicate_managed_infras(&state);
        assert_eq!(count, 1);

        let remaining = state.store.list_managed_infras().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "host-homelab-abc123");
        assert_eq!(remaining[0].name, "homelab");
        assert!(remaining[0]
            .endpoints
            .iter()
            .any(|e| e.url == "http://100.86.10.5:8420"));
        assert!(remaining[0]
            .endpoints
            .iter()
            .any(|e| e.url == "http://192.168.77.95:8420"));

        let updated_proj = state.store.get_project("proj-test").unwrap();
        assert_eq!(
            updated_proj.default_infra_id.as_deref(),
            Some("host-homelab-abc123")
        );
        assert_eq!(updated_proj.infra_bindings.len(), 1);
        assert_eq!(updated_proj.infra_bindings[0].infra_id, "host-homelab-abc123");
        assert_eq!(updated_proj.infra_bindings[0].label, None);

        let tombstones = state
            .store
            .get_system_setting::<std::collections::BTreeMap<String, chrono::DateTime<Utc>>>(
                "sync_tombstones",
            )
            .unwrap()
            .unwrap_or_default();
        assert!(tombstones.contains_key("infra-192-legacy"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn api_list_infra_environments_never_leaks_caller_bearer_over_plaintext_lan() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tmp = std::env::temp_dir().join(format!(
            "ae-infra-env-bearer-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = AppConfig {
            db_path: tmp.join("ae.db"),
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            ..AppConfig::default()
        };
        let store = Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        // Plaintext LAN OIDC infra (even if raw auth_mode is Disabled and daemon_auth_mode=oidc)
        // must fail closed BEFORE sending any HTTP request or leaking caller_bearer.
        let now = Utc::now();
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert("daemon_auth_mode".into(), "oidc".into());
        let lan_oidc_infra = ManagedInfraSpec {
            id: "infra-lan-oidc".into(),
            name: "LAN OIDC Box".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://192.168.1.99:8420".into(),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata,
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(lan_oidc_infra).unwrap();

        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer secret-caller-oidc-jwt".parse().unwrap(),
        );
        let resp = api_list_infra_environments(
            State(state.clone()),
            headers,
            axum::extract::Path("infra-lan-oidc".into()),
        )
        .await
        .expect("should return warning JSON without leaking credentials");
        let warning = resp.0.get("warning").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            warning.contains("insecure/unverified"),
            "expected insecure/unverified OIDC transport refusal, got: {warning}"
        );

        // Also test remote_infra_destroy_environment rejects path traversal env_id without hitting server!
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_bg = std::sync::Arc::clone(&hits);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().fallback(move || {
            let hits_bg = std::sync::Arc::clone(&hits_bg);
            async move {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }
        });
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let loopback_infra = ManagedInfraSpec {
            id: "infra-loopback-destroy".into(),
            name: "Loopback Box".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://127.0.0.1:{port}"),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(loopback_infra).unwrap();

        for bad_env_id in ["../secrets", "a/b", "env?foo=1", "env#frag", "bad id"] {
            remote_infra_destroy_environment(&state, "infra-loopback-destroy", bad_env_id).await;
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "malicious env_id path segments must never trigger outbound DELETE"
        );

        remote_infra_destroy_environment(&state, "infra-loopback-destroy", "env-valid_123").await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "valid env_id must issue outbound DELETE"
        );

        // remote_infra_provision_session must reject metadata SSRF and plaintext LAN OIDC
        let bad_url_infra = ManagedInfraSpec {
            id: "infra-metadata-ssrf".into(),
            name: "Metadata SSRF".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://169.254.169.254".into(),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        let ssrf_err = remote_infra_provision_session(
            &state,
            &bad_url_infra,
            "sess",
            "claude",
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("metadata SSRF endpoint must be rejected");
        assert!(
            ssrf_err.contains("invalid infra endpoint URL"),
            "unexpected error: {ssrf_err}"
        );

        let lan_oidc_spec = state.store.get_managed_infra("infra-lan-oidc").unwrap();
        let oidc_err = remote_infra_provision_session(
            &state,
            &lan_oidc_spec,
            "sess",
            "claude",
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("plaintext LAN OIDC provision must fail closed");
        assert!(
            oidc_err.contains("insecure/unverified"),
            "unexpected error: {oidc_err}"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn should_auto_sync_peer_to_version_syncs_upward_and_respects_opt_out() {
        let base = PeerAutoSyncCheck {
            is_local_hosted: false,
            is_local_dev_binary: false,
            env_disabled: false,
            peer_auto_update_enabled: None,
            peer_allow_client_ping_update: None,
            peer_version: Some("0.3.10".into()),
            fleet_target_version: Some("0.3.11".into()),
        };
        assert_eq!(
            should_auto_sync_peer_to_version(&base).as_deref(),
            Some("0.3.11")
        );

        // Equal or older target never triggers downgrade.
        assert!(should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
            peer_version: Some("0.3.11".into()),
            ..base.clone()
        })
        .is_none());
        assert!(should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
            peer_version: Some("0.3.12".into()),
            ..base.clone()
        })
        .is_none());

        // Local hosted, dev builds, env opt-out, and per-host opt-out are respected.
        assert!(should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
            is_local_hosted: true,
            ..base.clone()
        })
        .is_none());
        assert!(should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
            is_local_dev_binary: true,
            ..base.clone()
        })
        .is_none());
        assert!(should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
            peer_auto_update_enabled: Some(false),
            ..base.clone()
        })
        .is_none());
        assert!(should_auto_sync_peer_to_version(&PeerAutoSyncCheck {
            peer_allow_client_ping_update: Some(false),
            ..base
        })
        .is_none());
    }

    #[test]
    fn is_self_machine_infra_matches_standalone_endpoints_and_rejects_remote_or_loopback() {
        let tmp = std::env::temp_dir().join(format!("ae-self-infra-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);

        state
            .store
            .set_system_setting(LOCAL_MACHINE_INFRA_ID_KEY, &"host-labhost-01a267f3")
            .unwrap();
        let mut local_cfg = get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.endpoints = vec![
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://192.168.77.95:8420".into(),
                priority: 10,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "http://labhost.tailabc123.ts.net:8420".into(),
                priority: 20,
            },
        ];
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();

        let now = Utc::now();
        let mut standalone_self = ManagedInfraSpec {
            id: "homelab-5ee2ef81".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::ControlPlane,
            endpoint: "http://192.168.77.95:8430".into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "http://labhost.tailabc123.ts.net:8420".into(),
                priority: 20,
            }],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Offline,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        assert!(
            is_self_machine_infra(&state, &standalone_self),
            "standalone self machine must match by non-loopback endpoint even when id differs from local_machine_infra_id"
        );

        // Remote peer with distinct IP must NOT match self.
        standalone_self.id = "host-remote-peer".into();
        standalone_self.endpoint = "http://100.86.10.27:8420".into();
        standalone_self.endpoints = vec![InfraEndpointCandidate {
            kind: InfraEndpointKind::Tailscale,
            url: "http://100.86.10.27:8420".into(),
            priority: 20,
        }];
        assert!(!is_self_machine_infra(&state, &standalone_self));

        // Loopback-only endpoint must NEVER falsely match self across hosts.
        standalone_self.endpoint = "http://127.0.0.1:8420".into();
        standalone_self.endpoints = vec![];
        assert!(!is_self_machine_infra(&state, &standalone_self));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn updating_signal_is_omitted_from_public_info_and_exposed_only_behind_auth() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-update-signal-auth-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            db_path: tmp.join("ae.db"),
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        // Enable pairing-token auth on local infra so `/infra/v1/telemetry` enforces auth guards.
        let mut local_cfg = get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = InfraAuthMode::PairingToken;
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();
        let (tok, _) = load_or_generate_local_pairing_token(&state, true).unwrap();

        // 1. Public `/infra/v1/info` must NEVER expose `update_state`.
        let Json(public_info) = infra_v1_info(State(state.clone())).await;
        assert!(
            public_info.get("update_state").is_none(),
            "public /infra/v1/info must not leak update_state unauthenticated"
        );

        // 2. Unauthenticated `/infra/v1/telemetry` must fail closed with 401.
        let unauth_res = infra_v1_telemetry(State(state.clone()), HeaderMap::new()).await;
        assert!(
            matches!(unauth_res, Err((StatusCode::UNAUTHORIZED, _))),
            "unauthenticated /infra/v1/telemetry must be rejected"
        );

        // 3. Authenticated `/infra/v1/telemetry` and `/api/v1/local-infra` expose the updating fields.
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {tok}")).unwrap(),
        );
        let Json(telem) = infra_v1_telemetry(State(state.clone()), headers)
            .await
            .expect("authenticated telemetry must succeed");
        assert!(telem.get("updating").and_then(|v| v.as_bool()).is_some());
        assert!(telem.get("update_state").is_some());

        let Json(local_status) = api_get_local_infra(State(state.clone())).await;
        assert!(local_status.get("updating").and_then(|v| v.as_bool()).is_some());
        assert!(local_status.get("update_state").is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn net_r7_c1_filter_safe_probed_endpoints_blocks_cross_origin_https_mesh_and_priority_upgrade() {
        let existing = vec![InfraEndpointCandidate {
            kind: InfraEndpointKind::Lan,
            url: "http://192.168.1.50:8430".into(),
            priority: 10,
        }];
        let discovered = vec![
            // Attacker attempts to inject cross-origin HTTPS endpoints via .ts.net / .netbird.*
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "https://attacker.tail1234.ts.net:443".into(),
                priority: 1,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url: "https://evil.netbird.cloud".into(),
                priority: 1,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Netbird,
                url: "https://evil.netbird.attacker.com".into(),
                priority: 1,
            },
            // Arbitrary RFC1918 LAN IP on a different host must NOT be injected via unauthenticated probe
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://10.1.0.5:8430".into(),
                priority: 1,
            },
            // Legitimate CGNAT mesh IP discovery is allowed but MUST NOT outrank operator-configured origin
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "http://100.86.10.5:8430".into(),
                priority: 1,
            },
        ];
        let filtered =
            filter_safe_probed_endpoints("http://192.168.1.50:8430", &existing, discovered);
        assert_eq!(filtered.len(), 1, "only literal mesh IP discovery should survive: {filtered:?}");
        assert_eq!(filtered[0].url, "http://100.86.10.5:8430");
        assert!(
            filtered[0].priority > existing[0].priority,
            "cross-host discovered IP must NEVER outrank operator-configured origin"
        );

        // Loopback-configured origins must never ingest cross-host LAN or mesh IPs
        let loopback_filtered = filter_safe_probed_endpoints(
            "http://127.0.0.1:8420",
            &[],
            vec![
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: "http://10.1.0.5:8420".into(),
                    priority: 10,
                },
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Tailscale,
                    url: "http://100.86.10.5:8420".into(),
                    priority: 20,
                },
                InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: "http://127.0.0.1:8420".into(),
                    priority: 10,
                },
            ],
        );
        assert_eq!(loopback_filtered.len(), 1);
        assert_eq!(loopback_filtered[0].url, "http://127.0.0.1:8420");
    }

    #[test]
    fn net_r7_l1_csprng_pairing_token_has_256_bit_hex_entropy() {
        let t1 = generate_csprng_pairing_token().unwrap();
        let t2 = generate_csprng_pairing_token().unwrap();
        assert!(t1.starts_with("aei_"));
        assert_eq!(t1.len(), 4 + 64, "token must be aei_ + 64 hex chars (256 bits)");
        assert!(t1[4..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t1, t2);
    }

    #[tokio::test]
    async fn net_r7_h3_power_and_remote_config_fail_closed_on_insecure_oidc_and_imds() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-net-r7-h3-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = chrono::Utc::now();

        let insecure_oidc = ManagedInfraSpec {
            id: "infra-insecure-oidc".into(),
            name: "PlainOidc".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://192.168.1.77:8430".into(),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: None,
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(insecure_oidc).unwrap();

        let pwr_err = api_infra_power_action(
            State(state.clone()),
            AxumPath(("infra-insecure-oidc".into(), "reboot".into())),
        )
        .await
        .unwrap_err();
        assert_eq!(pwr_err.0, StatusCode::FORBIDDEN);

        let get_err = api_get_infra_remote_config(
            State(state.clone()),
            AxumPath("infra-insecure-oidc".into()),
        )
        .await
        .unwrap_err();
        assert_eq!(get_err.0, StatusCode::FORBIDDEN);

        let put_err = api_put_infra_remote_config(
            State(state.clone()),
            AxumPath("infra-insecure-oidc".into()),
            Json(json!({})),
        )
        .await
        .unwrap_err();
        assert_eq!(put_err.0, StatusCode::FORBIDDEN);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_linux_disk_io_psi_and_local_mounts() {
        let psi = "some avg10=42.75 avg60=18.20 avg300=9.10 total=123456\nfull avg10=12.00 avg60=5.00 avg300=2.00 total=4567\n";
        assert_eq!(parse_proc_pressure_io_avg10(psi), Some(42.8));

        let diskstats = "\
   8       0 sda 100 0 2000 50 300 0 4000 80 0 1200 130
   8       1 sda1 90 0 1800 45 250 0 3600 75 0 1100 120
   7       0 loop0 10 0 20 1 0 0 0 0 0 5 1
 253       0 dm-0 500 0 8000 100 600 0 9000 150 0 250 250
";
        let parsed = parse_proc_diskstats(diskstats);
        assert_eq!(parsed.get("sda1"), Some(&(1800, 3600, 1100)));
        assert_eq!(parsed.get("dm-0"), Some(&(8000, 9000, 250)));
        assert!(!parsed.contains_key("loop0"));

        let mounts = "\
/dev/mapper/ubuntu--vg-ubuntu--lv / ext4 rw,relatime 0 0
/dev/sda1 /storage3 ext4 rw,relatime 0 0
/dev/loop0 /snap/core22/123 squashfs ro 0 0
/dev/sda2 /boot/efi vfat rw 0 0
tmpfs /run tmpfs rw 0 0
/dev/nvme0n1p2 /mnt/my\\040data xfs rw 0 0
";
        let local = parse_proc_mounts_local(mounts);
        assert_eq!(local.len(), 3);
        assert_eq!(local[0], ("/dev/mapper/ubuntu--vg-ubuntu--lv".into(), "/".into(), "ext4".into()));
        assert_eq!(local[1], ("/dev/sda1".into(), "/storage3".into(), "ext4".into()));
        assert_eq!(local[2], ("/dev/nvme0n1p2".into(), "/mnt/my data".into(), "xfs".into()));

        assert_eq!(parent_block_device("sda1").as_deref(), Some("sda"));
        assert_eq!(parent_block_device("nvme0n1p2").as_deref(), Some("nvme0n1"));
        assert_eq!(parent_block_device("dm-0"), None);
    }

    #[test]
    fn parses_macos_df_kl_disks_and_marks_db_mount() {
        let df_out = "\
Filesystem     1024-blocks      Used Available Capacity iused      ifree %iused  Mounted on
/dev/disk3s1s1   971350180 420000000 500000000    46%  400000 4000000000    0%   /
/dev/disk4s1    1953525164 900000000 950000000    49%   50000 1000000000    0%   /Volumes/Fast SSD
devfs                  200       200         0   100%     700          0  100%   /dev
";
        let disks = parse_macos_df_kl_disks(
            df_out,
            Some(Path::new("/Volumes/Fast SSD/metrodeck/auto-entity.db")),
        );
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].mount_point, "/");
        assert!(!disks[0].is_db_disk);
        assert_eq!(disks[1].mount_point, "/Volumes/Fast SSD");
        assert!(disks[1].is_db_disk);
    }
}
