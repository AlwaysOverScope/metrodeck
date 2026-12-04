use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn git_cmd(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn utc_rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn main() {
    let sha = git_cmd(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let full_sha = git_cmd(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let branch =
        git_cmd(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .output()
        .map(|o| o.status.success() && !o.stdout.is_empty())
        .unwrap_or(false);
    let build_time = utc_rfc3339_now();
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".into());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());

    println!("cargo:rustc-env=AE_GIT_SHA={sha}");
    println!("cargo:rustc-env=AE_GIT_FULL_SHA={full_sha}");
    println!("cargo:rustc-env=AE_GIT_BRANCH={branch}");
    println!("cargo:rustc-env=AE_GIT_DIRTY={dirty}");
    println!("cargo:rustc-env=AE_BUILD_TIME={build_time}");
    println!("cargo:rustc-env=AE_TARGET_TRIPLE={target}");
    println!("cargo:rustc-env=AE_BUILD_PROFILE={profile}");

    // Re-run when HEAD changes (handles normal repos and worktrees cleanly).
    if let Some(git_dir) = git_cmd(&["rev-parse", "--git-dir"]) {
        let head = Path::new(&git_dir).join("HEAD");
        if head.exists() {
            println!("cargo:rerun-if-changed={}", head.display());
        }
    }
    println!("cargo:rerun-if-env-changed=AE_RELEASE_CHANNEL");
}
