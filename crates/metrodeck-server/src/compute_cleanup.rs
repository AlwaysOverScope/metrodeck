//! Making sure a local compute job leaves nothing behind.
//!
//! A job's command can start background programs, daemonize, or outlive its parent shell, and the
//! daemon itself can restart (for an update) while a job runs. This module finds the processes a
//! job left running, removes its sandbox folder even when the job made parts of it read-only, and
//! keeps a small record per running job on disk so a daemon that restarted mid-job can stop the
//! leftovers, clean up, and report the job as interrupted instead of losing it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use metrodeck_protocol::compute::{ComputeJobRecord, ComputeJobStatus};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::AppState;

/// Set in every local job's environment. On Linux the sweep also finds processes by it, which
/// catches programs that moved out of the sandbox folder.
pub(crate) const JOB_ENV_TAG: &str = "METRODECK_COMPUTE_JOB";

/// What the daemon writes down while a local job runs, so a later daemon can clean up after it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RunningJobMarker {
    pub job_id: String,
    pub sandbox_dir: PathBuf,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub record: Option<ComputeJobRecord>,
}

pub(crate) fn running_markers_dir(compute_root: &Path) -> PathBuf {
    compute_root.join("running")
}

fn marker_path(compute_root: &Path, job_id: &str) -> PathBuf {
    running_markers_dir(compute_root).join(format!("{job_id}.json"))
}

pub(crate) fn write_running_marker(compute_root: &Path, marker: &RunningJobMarker) {
    let dir = running_markers_dir(compute_root);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    if let Ok(body) = serde_json::to_vec(marker) {
        let _ = crate::net_security::write_secret_file_atomic(
            &marker_path(compute_root, &marker.job_id),
            &body,
        );
    }
}

pub(crate) fn remove_running_marker(compute_root: &Path, job_id: &str) {
    let _ = std::fs::remove_file(marker_path(compute_root, job_id));
}

/// Remove a folder tree even when the job left read-only folders in it (Go's module cache, some
/// cargo and npm caches do), which make a plain `remove_dir_all` fail halfway.
pub(crate) fn remove_dir_forcefully(path: &Path) {
    if std::fs::symlink_metadata(path).is_err() {
        return;
    }
    if std::fs::remove_dir_all(path).is_ok() {
        return;
    }
    make_tree_writable(path);
    if let Err(e) = std::fs::remove_dir_all(path) {
        tracing::warn!(path = %path.display(), error = %e, "could not remove compute job folder");
    }
}

fn make_tree_writable(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o700 != 0o700 {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700));
        }
    }
    #[cfg(not(unix))]
    {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(path, perms);
    }
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            make_tree_writable(&entry.path());
        }
    }
}

/// Remove a folder off the async runtime when there is one: a build's folder can hold gigabytes.
pub(crate) fn remove_dir_in_background(path: PathBuf) {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || remove_dir_forcefully(&path));
        }
        Err(_) => remove_dir_forcefully(&path),
    }
}

/// One process as the sweep sees it.
#[derive(Debug, Clone)]
pub(crate) struct ProcInfo {
    pub pid: u32,
    pub started: Option<SystemTime>,
    pub cwd: Option<PathBuf>,
    pub exe: Option<PathBuf>,
    pub job_tag: Option<String>,
}

/// Whether `p` belongs to the job: it started no earlier than the job did, and it either runs
/// inside the job's folder, runs a program from it, or carries the job's tag.
pub(crate) fn process_belongs_to_job(
    p: &ProcInfo,
    job_id: &str,
    sandbox_dirs: &[PathBuf],
    not_before: SystemTime,
) -> bool {
    if p.job_tag.as_deref() == Some(job_id) {
        return true;
    }
    // A process that already ran before the job started is someone else's, such as a terminal
    // the owner opened inside the folder to look around.
    let slack = Duration::from_secs(2);
    match p.started {
        Some(t) if t + slack >= not_before => {}
        _ => return false,
    }
    let inside = |path: &Option<PathBuf>| {
        path.as_deref()
            .is_some_and(|p| sandbox_dirs.iter().any(|d| p.starts_with(d)))
    };
    inside(&p.cwd) || inside(&p.exe)
}

fn sandbox_dir_forms(sandbox_dir: &Path) -> Vec<PathBuf> {
    let mut forms = vec![sandbox_dir.to_path_buf()];
    if let Ok(c) = std::fs::canonicalize(sandbox_dir) {
        if c != sandbox_dir {
            forms.push(c);
        }
    }
    forms
}

/// Processes of this user that belong to the job (see [`process_belongs_to_job`]).
pub(crate) fn find_job_processes(
    job_id: &str,
    sandbox_dir: &Path,
    not_before: SystemTime,
) -> Vec<u32> {
    let own = std::process::id();
    let dirs = sandbox_dir_forms(sandbox_dir);
    list_processes()
        .into_iter()
        .filter(|p| p.pid > 1 && p.pid != own)
        .filter(|p| process_belongs_to_job(p, job_id, &dirs, not_before))
        .map(|p| p.pid)
        .collect()
}

/// Stop every process the job left behind. Repeats a few times because a dying shell's children
/// can fork once more while the sweep runs. Returns how many processes it stopped.
pub(crate) fn kill_job_processes(
    job_id: &str,
    sandbox_dir: &Path,
    not_before: SystemTime,
) -> usize {
    let mut killed: HashSet<u32> = HashSet::new();
    for _ in 0..5 {
        let pids = find_job_processes(job_id, sandbox_dir, not_before);
        let fresh: Vec<u32> = pids.into_iter().filter(|p| !killed.contains(p)).collect();
        if fresh.is_empty() {
            break;
        }
        for pid in &fresh {
            #[cfg(unix)]
            unsafe {
                // Resume first, so a job paused by the CPU throttle can take the kill.
                let _ = libc::kill(*pid as libc::pid_t, libc::SIGCONT);
                let _ = libc::kill(*pid as libc::pid_t, libc::SIGKILL);
            }
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            killed.insert(*pid);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    killed.len()
}

#[cfg(target_os = "macos")]
fn list_processes() -> Vec<ProcInfo> {
    use std::ffi::CStr;
    use std::mem::size_of;

    let mut out = Vec::new();
    unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if count <= 0 {
            return out;
        }
        let cap = count as usize + 128;
        let mut pids: Vec<libc::pid_t> = vec![0; cap];
        let got = libc::proc_listallpids(
            pids.as_mut_ptr() as *mut libc::c_void,
            (cap * size_of::<libc::pid_t>()) as libc::c_int,
        );
        if got <= 0 {
            return out;
        }
        pids.truncate((got as usize).min(cap));
        let uid = libc::getuid();
        for pid in pids {
            if pid <= 0 {
                continue;
            }
            let mut bsd: libc::proc_bsdinfo = std::mem::zeroed();
            let bsd_size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
            if libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut bsd as *mut _ as *mut libc::c_void,
                bsd_size,
            ) != bsd_size
            {
                continue;
            }
            if bsd.pbi_uid != uid {
                continue;
            }
            let started = Some(
                UNIX_EPOCH
                    + Duration::from_secs(bsd.pbi_start_tvsec)
                    + Duration::from_micros(bsd.pbi_start_tvusec),
            );
            let mut vp: libc::proc_vnodepathinfo = std::mem::zeroed();
            let vp_size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
            let cwd = if libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                &mut vp as *mut _ as *mut libc::c_void,
                vp_size,
            ) == vp_size
            {
                let raw = vp.pvi_cdir.vip_path.as_ptr() as *const libc::c_char;
                let s = CStr::from_ptr(raw).to_string_lossy().into_owned();
                (!s.is_empty()).then(|| PathBuf::from(s))
            } else {
                None
            };
            let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
            let n =
                libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32);
            let exe = if n > 0 {
                buf.truncate(n as usize);
                Some(PathBuf::from(String::from_utf8_lossy(&buf).into_owned()))
            } else {
                None
            };
            out.push(ProcInfo {
                pid: pid as u32,
                started,
                cwd,
                exe,
                job_tag: None,
            });
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn list_processes() -> Vec<ProcInfo> {
    let boot_time = std::fs::read_to_string("/proc/stat").ok().and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("btime "))
            .and_then(|v| v.trim().parse::<u64>().ok())
    });
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let ticks = if ticks > 0 { ticks as u64 } else { 100 };
    let uid = unsafe { libc::getuid() };
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let base = entry.path();
        {
            use std::os::unix::fs::MetadataExt;
            match std::fs::metadata(&base) {
                Ok(m) if m.uid() == uid => {}
                _ => continue,
            }
        }
        let started = std::fs::read_to_string(base.join("stat"))
            .ok()
            .and_then(|raw| {
                let rparen = raw.rfind(')')?;
                // Fields after the command name start at field 3 (state); starttime is field 22.
                let start_ticks: u64 =
                    raw[rparen + 1..].split_whitespace().nth(19)?.parse().ok()?;
                Some(
                    UNIX_EPOCH
                        + Duration::from_secs(boot_time?)
                        + Duration::from_millis(start_ticks * 1000 / ticks),
                )
            });
        let job_tag = std::fs::read(base.join("environ")).ok().and_then(|env| {
            let prefix = format!("{JOB_ENV_TAG}=");
            env.split(|b| *b == 0).find_map(|kv| {
                let s = std::str::from_utf8(kv).ok()?;
                s.strip_prefix(prefix.as_str()).map(str::to_string)
            })
        });
        out.push(ProcInfo {
            pid,
            started,
            cwd: std::fs::read_link(base.join("cwd")).ok(),
            exe: std::fs::read_link(base.join("exe")).ok(),
            job_tag,
        });
    }
    out
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn list_processes() -> Vec<ProcInfo> {
    Vec::new()
}

/// Run once at daemon start, before it takes requests. For every job a previous daemon left
/// running: stop its leftover processes, record it as interrupted (so whoever sent it gets an
/// answer instead of "no such job"), and remove its folder and files. Also removes any folder or
/// profile in the compute area that no job owns, since no job can be running yet.
pub fn recover_local_jobs_after_restart(state: &AppState) -> usize {
    let compute_root = crate::compute::local_compute_root_dir(state);
    let markers_dir = running_markers_dir(&compute_root);
    let mut recovered = 0;
    if let Ok(entries) = std::fs::read_dir(&markers_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let marker: Option<RunningJobMarker> = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            let _ = std::fs::remove_file(&path);
            let Some(marker) = marker else { continue };
            if !is_safe_job_id(&marker.job_id) {
                continue;
            }
            let not_before: SystemTime = marker.started_at.into();
            let killed = kill_job_processes(&marker.job_id, &marker.sandbox_dir, not_before);
            record_interrupted_job(state, &marker, killed);
            recovered += 1;
        }
    }
    sweep_unowned_compute_files(&compute_root);
    if recovered > 0 {
        tracing::warn!(
            recovered,
            "stopped and cleaned up compute jobs a previous daemon left running"
        );
    }
    recovered
}

fn is_safe_job_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn record_interrupted_job(state: &AppState, marker: &RunningJobMarker, killed: usize) {
    let now = Utc::now();
    let reason = "daemon_restarted".to_string();
    let error = format!(
        "the machine's MetroDeck daemon restarted while this job was running, so the job was \
         stopped{} and its folder removed; run it again",
        if killed > 0 {
            format!(" ({killed} leftover process(es) ended)")
        } else {
            String::new()
        }
    );
    let duration_ms = now
        .signed_duration_since(marker.started_at)
        .num_milliseconds()
        .max(0) as u64;
    let (infra_id, project_id) = match marker.record {
        Some(ref rec) => {
            let mut rec = rec.clone();
            rec.status = ComputeJobStatus::Failed;
            rec.kill_reason = Some(reason.clone());
            rec.error = Some(error.clone());
            rec.finished_at = Some(now);
            rec.duration_ms = Some(duration_ms);
            let ids = (rec.infra_id.clone(), rec.project_id.clone());
            state.compute.insert_job(rec);
            ids
        }
        None => (crate::self_host::EMBEDDED_LOCAL_INFRA_ID.to_string(), None),
    };
    let _ = state.store.append_event(
        "compute.job_finished",
        Some(infra_id.clone()),
        project_id,
        json!({
            "job_id": marker.job_id,
            "infra_id": infra_id,
            "status": ComputeJobStatus::Failed,
            "exit_code": null,
            "duration_ms": duration_ms,
            "kill_reason": reason,
            "error": error,
            "leftover_processes_killed": killed,
        }),
    );
}

/// Remove job folders, profiles and env files that no running job owns.
fn sweep_unowned_compute_files(compute_root: &Path) {
    for sub in ["jobs", "seatbelt", "env"] {
        let Ok(entries) = std::fs::read_dir(compute_root.join(sub)) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let is_dir = std::fs::symlink_metadata(&p)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if is_dir {
                remove_dir_in_background(p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "mdt-cleanup-{tag}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_process_is_the_jobs_only_if_it_started_after_the_job_and_lives_in_its_folder() {
        let dir = PathBuf::from("/data/compute-sandboxes/jobs/cjob_a");
        let dirs = vec![dir.clone()];
        let t0 = SystemTime::now();
        let later = t0 + Duration::from_secs(30);
        let earlier = t0 - Duration::from_secs(3600);
        let p = |started, cwd: &str, exe: &str, tag: Option<&str>| ProcInfo {
            pid: 10,
            started: Some(started),
            cwd: Some(PathBuf::from(cwd)),
            exe: Some(PathBuf::from(exe)),
            job_tag: tag.map(str::to_string),
        };
        assert!(process_belongs_to_job(
            &p(
                later,
                "/data/compute-sandboxes/jobs/cjob_a/ore",
                "/bin/bash",
                None
            ),
            "cjob_a",
            &dirs,
            t0
        ));
        assert!(process_belongs_to_job(
            &p(
                later,
                "/",
                "/data/compute-sandboxes/jobs/cjob_a/target/debug/t",
                None
            ),
            "cjob_a",
            &dirs,
            t0
        ));
        // Somebody's terminal opened in the folder before the job began is left alone.
        assert!(!process_belongs_to_job(
            &p(
                earlier,
                "/data/compute-sandboxes/jobs/cjob_a",
                "/bin/zsh",
                None
            ),
            "cjob_a",
            &dirs,
            t0
        ));
        // A sibling job's folder only shares a prefix.
        assert!(!process_belongs_to_job(
            &p(
                later,
                "/data/compute-sandboxes/jobs/cjob_ab",
                "/bin/sh",
                None
            ),
            "cjob_a",
            &dirs,
            t0
        ));
        // The tag finds a program that left the folder.
        assert!(process_belongs_to_job(
            &p(later, "/", "/bin/sleep", Some("cjob_a")),
            "cjob_a",
            &dirs,
            t0
        ));
        assert!(!process_belongs_to_job(
            &p(later, "/", "/bin/sleep", Some("cjob_b")),
            "cjob_a",
            &dirs,
            t0
        ));
    }

    #[test]
    fn a_folder_with_read_only_parts_is_still_removed() {
        let d = tmpdir("ro");
        let inner = d.join("pkg/mod/cache");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("f.txt"), b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o500)).unwrap();
            std::fs::set_permissions(d.join("pkg"), std::fs::Permissions::from_mode(0o500))
                .unwrap();
        }
        remove_dir_forcefully(&d);
        assert!(!d.exists());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_background_program_left_in_the_job_folder_is_found_and_stopped() {
        let d = tmpdir("bg");
        let started = SystemTime::now();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&d)
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::sleep(Duration::from_millis(200));
        assert!(find_job_processes("cjob_bg", &d, started).contains(&pid));
        assert!(kill_job_processes("cjob_bg", &d, started) >= 1);
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(!find_job_processes("cjob_bg", &d, started).contains(&pid));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_job_cut_off_by_a_restart_is_stopped_reported_and_cleaned_up() {
        let data = tmpdir("restart");
        let config = crate::state::AppConfig {
            db_path: data.join("metrodeck.db"),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(config, store);
        let root = crate::compute::local_compute_root_dir(&state);
        let job_dir = root.join("jobs").join("cjob_cut");
        let stray_dir = root.join("jobs").join("cjob_stray");
        std::fs::create_dir_all(&job_dir).unwrap();
        std::fs::create_dir_all(&stray_dir).unwrap();
        std::fs::create_dir_all(root.join("seatbelt")).unwrap();
        std::fs::write(root.join("seatbelt").join("cjob_cut.sb"), b"(version 1)").unwrap();
        let started_at = Utc::now() - chrono::Duration::seconds(5);
        write_running_marker(
            &root,
            &RunningJobMarker {
                job_id: "cjob_cut".into(),
                sandbox_dir: job_dir.clone(),
                started_at,
                record: None,
            },
        );
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&job_dir)
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));

        assert_eq!(recover_local_jobs_after_restart(&state), 1);
        assert!(
            !child.wait().unwrap().success(),
            "the leftover program must be stopped"
        );
        for _ in 0..50 {
            if !job_dir.exists() && !stray_dir.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!job_dir.exists() && !stray_dir.exists());
        assert!(!root.join("seatbelt").join("cjob_cut.sb").exists());
        assert!(!marker_path(&root, "cjob_cut").exists());
        let finished = state
            .store
            .list_recent_events_by_types(&["compute.job_finished"], 10)
            .unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].payload["job_id"], "cjob_cut");
        assert_eq!(finished[0].payload["kill_reason"], "daemon_restarted");
        // Running it twice finds nothing more to do.
        assert_eq!(recover_local_jobs_after_restart(&state), 0);
        let _ = std::fs::remove_dir_all(&data);
    }
}
