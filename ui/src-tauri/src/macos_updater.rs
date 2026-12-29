//! In-place macOS Desktop App updates.
//!
//! Opening the downloaded DMG and asking the user to drag MetroDeck into Applications fails in
//! practice: Finder asks to replace the existing app, then can't, because the running app is
//! using its own bundle. Instead:
//!
//! 1. [`prepare`]: mount the verified DMG read-only and hidden, copy its app next to the
//!    installed one (same volume, so the swap is an atomic rename), check that it is the same
//!    app (bundle id, code-signing team) at the expected version with a valid signature, and
//!    clear the download quarantine flag (avoids App Translocation).
//! 2. [`spawn_swap_helper`]: start a detached helper that waits for this process to exit, swaps
//!    the bundles (keeping the old one as a backup), relaunches, and rolls back to the old app
//!    if the new one doesn't stay running.
//!
//! Where an in-place swap isn't possible (dev builds, a translocated or read-only app,
//! /Applications not writable), [`installed_bundle_for_update`] says why and the caller falls
//! back to opening the DMG.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Shell helper that performs the swap after the app has quit.
/// Args: PID TARGET STAGED BACKUP LOG [LAUNCHER]
pub const SWAP_HELPER_SCRIPT: &str = r#"#!/bin/sh
# MetroDeck in-place updater helper (written by the app; safe to delete).
set -u
trap 'rm -f -- "$0"' EXIT
PID="$1"; TARGET="$2"; STAGED="$3"; BACKUP="$4"; LOG="$5"; LAUNCHER="${6:-/usr/bin/open}"
log() { printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$LOG"; }
matching_pids() {
  /bin/ps -ww -eo pid=,ppid=,command= | MD_MATCH_PREFIX="$TARGET/Contents/MacOS/" /usr/bin/awk -v self="$$" '
    BEGIN { p = ENVIRON["MD_MATCH_PREFIX"] }
    {
      pid = $1
      ppid = $2
      cmd = $0
      sub(/^[[:space:]]*[0-9]+[[:space:]]+[0-9]+[[:space:]]+/, "", cmd)
      if (pid != self && ppid != self && p != "" && index(cmd, p) > 0) print pid
    }
  '
}
running() { [ -n "$(matching_pids)" ]; }

log "waiting for MetroDeck (pid $PID) to quit"
i=0
while /bin/kill -0 "$PID" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt 240 ]; then
    log "MetroDeck did not quit; update cancelled, nothing changed"
    rm -rf -- "$STAGED"
    exit 1
  fi
  sleep 0.5
done

if ! /usr/bin/codesign --verify --deep --strict -- "$STAGED" >/dev/null 2>&1; then
  log "staged bundle failed pre-swap codesign verification; update cancelled, nothing changed"
  rm -rf -- "$STAGED"
  exit 1
fi

rm -rf -- "$BACKUP"
if ! mv -- "$TARGET" "$BACKUP"; then
  log "could not move the old app aside; update cancelled"
  rm -rf -- "$STAGED"
  "$LAUNCHER" "$TARGET"
  exit 1
fi
if ! mv -- "$STAGED" "$TARGET"; then
  log "could not move the new app into place; restoring the old app"
  mv -- "$BACKUP" "$TARGET"
  "$LAUNCHER" "$TARGET"
  exit 1
fi

log "launching the new version"
"$LAUNCHER" "$TARGET"
i=0
until running; do
  i=$((i + 1))
  if [ "$i" -gt 30 ]; then break; fi
  sleep 0.5
done
sleep 3
if running; then
  rm -rf -- "$BACKUP"
  log "update complete"
  exit 0
fi

log "new version did not stay running; rolling back"
for p in $(matching_pids); do
  /bin/kill -TERM "$p" 2>/dev/null || true
done
rm -rf -- "$TARGET.failed"
mv -- "$TARGET" "$TARGET.failed" 2>/dev/null
mv -- "$BACKUP" "$TARGET"
rm -rf -- "$TARGET.failed"
"$LAUNCHER" "$TARGET"
exit 1
"#;

/// The `.app` bundle containing `exe` (`…/X.app/Contents/MacOS/bin`), if any.
pub fn bundle_of_executable(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let is_bundle = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension().is_some_and(|e| e == "app");
    is_bundle.then(|| bundle.to_path_buf())
}

/// Why `bundle` can't be updated in place, if it can't.
pub fn in_place_blocker(bundle: &Path) -> Option<String> {
    let text = bundle.to_string_lossy();
    if text.contains("/AppTranslocation/") {
        return Some(
            "macOS is running MetroDeck from a temporary read-only copy (App Translocation). \
             Move MetroDeck to Applications and open it from there."
                .into(),
        );
    }
    if text.starts_with("/Volumes/") {
        return Some("MetroDeck is running from a disk image. Install it into Applications first.".into());
    }
    let Some(parent) = bundle.parent() else {
        return Some("Could not resolve the MetroDeck install folder.".into());
    };
    // The swap renames inside this folder, so it must be writable by this user.
    let probe = parent.join(format!(".metrodeck-write-probe-{}", std::process::id()));
    match fs::create_dir(&probe) {
        Ok(()) => {
            let _ = fs::remove_dir(&probe);
            None
        }
        Err(e) => Some(format!("{} isn't writable by this user ({e}).", parent.display())),
    }
}

/// The installed bundle to update, or why an in-place update isn't possible here.
pub fn installed_bundle_for_update() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not locate MetroDeck: {e}"))?;
    let bundle = bundle_of_executable(&exe)
        .ok_or_else(|| "MetroDeck isn't running from an app bundle (development build).".to_string())?;
    match in_place_blocker(&bundle) {
        Some(reason) => Err(reason),
        None => Ok(bundle),
    }
}

#[derive(Debug, Clone)]
pub struct PreparedUpdate {
    pub target: PathBuf,
    pub staged: PathBuf,
    pub backup: PathBuf,
}

fn plist_value(bundle: &Path, key: &str) -> Option<String> {
    let out = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", &format!("Print :{key}")])
        .arg(bundle.join("Contents").join("Info.plist"))
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Code-signing team of a bundle; `None` when ad-hoc signed or unsigned.
fn signing_team(bundle: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign")
        .args(["-dv", "--"])
        .arg(bundle)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stderr);
    text.lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != "not set")
        .map(String::from)
}

/// Returns true iff `bundle` is signed by an Apple `Developer ID Application:` certificate.
#[cfg_attr(debug_assertions, allow(dead_code))]
fn has_developer_id_authority(bundle: &Path) -> bool {
    let Ok(out) = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=2", "--"])
        .arg(bundle)
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .any(|l| l.trim().starts_with("Authority=Developer ID Application:"))
}

fn run(cmd: &mut Command, what: &str) -> Result<(), String> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{what} failed to start: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

struct Mounted(PathBuf);
impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/hdiutil")
            .args(["detach", "-force", "-quiet"])
            .arg(&self.0)
            .output();
        let _ = fs::remove_dir(&self.0);
    }
}

/// Copies the app out of a verified `dmg` next to `target` and checks it is safe to swap in.
/// On error nothing is left behind and `target` is untouched.
pub fn prepare(dmg: &Path, target: &Path, expected_version: &str, nonce: &str) -> Result<PreparedUpdate, String> {
    let parent = target.parent().ok_or("Invalid install folder")?;
    let name = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "MetroDeck".into());
    let staged = parent.join(format!(".{name}-update-{nonce}.app"));
    let backup = parent.join(format!(".{name}-previous-{nonce}.app"));

    let result = (|| {
        let mount_point = std::env::temp_dir().join(format!("metrodeck-update-{nonce}"));
        fs::create_dir_all(&mount_point).map_err(|e| format!("Could not create mount point: {e}"))?;
        run(
            Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nobrowse", "-noautoopen", "-readonly", "-quiet", "-mountpoint"])
                .arg(&mount_point)
                .arg(dmg),
            "Mounting the update",
        )?;
        let mounted = Mounted(mount_point);

        let source = fs::read_dir(&mounted.0)
            .map_err(|e| format!("Could not read the update image: {e}"))?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.extension().is_some_and(|e| e == "app")
                    && fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
            })
            .ok_or("The update image contains no app")?;

        run(
            Command::new("/usr/bin/ditto").arg(&source).arg(&staged),
            "Copying the new version",
        )?;
        drop(mounted);

        let want_id = plist_value(target, "CFBundleIdentifier");
        let got_id = plist_value(&staged, "CFBundleIdentifier");
        if want_id.is_none() || want_id != got_id {
            return Err(format!("The update is a different app ({got_id:?}, expected {want_id:?})"));
        }
        let got_ver = plist_value(&staged, "CFBundleShortVersionString");
        if got_ver.as_deref() != Some(expected_version) {
            return Err(format!("The update is version {got_ver:?}, expected {expected_version}"));
        }
        run(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict", "--"])
                .arg(&staged),
            "Verifying the new version's signature",
        )?;

        let target_team = signing_team(target);
        let staged_team = signing_team(&staged);
        #[cfg(not(debug_assertions))]
        {
            let Some(team) = target_team else {
                return Err(
                    "Installed app has no Apple Developer TeamIdentifier; refusing unverified in-place update"
                        .into(),
                );
            };
            if staged_team.as_deref() != Some(team.as_str()) {
                return Err("The update is signed by a different developer; refusing to install it".into());
            }
            if !has_developer_id_authority(&staged) {
                return Err(
                    "The update is not signed with an Apple Developer ID Application certificate; refusing to install it"
                        .into(),
                );
            }
            run(
                Command::new("/usr/sbin/spctl")
                    .args(["--assess", "--type", "execute"])
                    .arg(&staged),
                "Verifying Gatekeeper assessment for the new version",
            )?;
        }
        #[cfg(debug_assertions)]
        {
            if let Some(team) = target_team {
                if staged_team.as_deref() != Some(team.as_str()) {
                    return Err("The update is signed by a different developer; refusing to install it".into());
                }
            }
        }

        // Only strip quarantine strictly after bundle ID, version, codesign, Developer ID,
        // team-ID, and Gatekeeper checks have all passed (prevents App Translocation on relaunch).
        let _ = Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine", "--"])
            .arg(&staged)
            .output();

        Ok(())
    })();

    match result {
        Ok(()) => Ok(PreparedUpdate { target: target.to_path_buf(), staged, backup }),
        Err(e) => {
            let _ = fs::remove_dir_all(&staged);
            Err(e)
        }
    }
}

/// Starts the detached swap helper; the caller must then exit the app.
pub fn spawn_swap_helper(
    prepared: &PreparedUpdate,
    work_dir: &Path,
    nonce: &str,
    launcher: Option<&Path>,
) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;
    use std::io::Write;

    let script = work_dir.join(format!("swap-{nonce}.sh"));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&script)
        .map_err(|e| format!("Could not write the update helper: {e}"))?;
    f.write_all(SWAP_HELPER_SCRIPT.as_bytes())
        .map_err(|e| format!("Could not write the update helper: {e}"))?;
    drop(f);

    let log = work_dir.join("macos-update.log");
    let mut cmd = Command::new("/bin/sh");
    cmd.arg(&script)
        .arg(std::process::id().to_string())
        .arg(&prepared.target)
        .arg(&prepared.staged)
        .arg(&prepared.backup)
        .arg(&log);
    if let Some(l) = launcher {
        cmd.arg(l);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Could not start the update helper: {e}"))?;
    Ok(log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("md-macupd-{tag}-{}-{}", std::process::id(), rand_suffix()));
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn rand_suffix() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64
    }

    /// A fake app bundle whose executable is a shell script.
    fn fake_app(dir: &Path, name: &str, version: &str, exec_body: &str) -> PathBuf {
        let app = dir.join(format!("{name}.app"));
        let macos = app.join("Contents").join("MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::write(
            app.join("Contents").join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.metrodeck.test</string>
<key>CFBundleExecutable</key><string>app</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        let exe = macos.join("app");
        fs::write(&exe, format!("#!/bin/sh\n{exec_body}\n")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        app
    }

    /// Test launcher: runs the bundle's executable in the background, like `open` would.
    fn launcher(dir: &Path) -> PathBuf {
        let l = dir.join("launch.sh");
        fs::write(&l, "#!/bin/sh\n\"$1/Contents/MacOS/app\" >/dev/null 2>&1 &\n").unwrap();
        fs::set_permissions(&l, fs::Permissions::from_mode(0o755)).unwrap();
        l
    }

    fn run_helper(pid: u32, target: &Path, staged: &Path, backup: &Path, log: &Path, launch: &Path) -> bool {
        let script = target.parent().unwrap().join("helper.sh");
        fs::write(&script, SWAP_HELPER_SCRIPT).unwrap();
        Command::new("/bin/sh")
            .arg(&script)
            .arg(pid.to_string())
            .arg(target)
            .arg(staged)
            .arg(backup)
            .arg(log)
            .arg(launch)
            .status()
            .unwrap()
            .success()
    }

    fn version_of(app: &Path) -> Option<String> {
        plist_value(app, "CFBundleShortVersionString")
    }

    fn sign_fake_app(app: &Path) {
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--deep", "--sign", "-", "--"])
            .arg(app)
            .status()
            .expect("codesign must be available on macOS");
        assert!(status.success(), "ad-hoc codesign failed for {}", app.display());
    }

    fn kill_bundle(app: &Path) {
        let _ = Command::new("/usr/bin/pkill")
            .arg("-f")
            .arg(format!("{}/Contents/MacOS/", app.display()))
            .status();
    }

    #[test]
    fn finds_the_bundle_of_the_running_executable() {
        assert_eq!(
            bundle_of_executable(Path::new("/Applications/MetroDeck.app/Contents/MacOS/metrodeck-app")),
            Some(PathBuf::from("/Applications/MetroDeck.app"))
        );
        assert_eq!(bundle_of_executable(Path::new("/Users/x/dev/target/debug/metrodeck-app")), None);
    }

    #[test]
    fn translocated_or_mounted_copies_are_never_swapped() {
        let t = in_place_blocker(Path::new(
            "/private/var/folders/bd/x/T/AppTranslocation/42FB/d/MetroDeck.app",
        ));
        assert!(t.unwrap().contains("App Translocation"));
        assert!(in_place_blocker(Path::new("/Volumes/MetroDeck/MetroDeck.app")).is_some());
        let dir = tmp("writable");
        assert_eq!(in_place_blocker(&dir.join("MetroDeck.app")), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn swap_waits_for_quit_installs_and_relaunches_the_new_version() {
        let dir = tmp("swap");
        let target = fake_app(&dir, "MetroDeck", "1.0.0", "sleep 30");
        let staged = fake_app(&dir, ".MetroDeck-update", "1.1.0", "sleep 30");
        sign_fake_app(&staged);
        let backup = dir.join(".MetroDeck-previous.app");
        let log = dir.join("update.log");
        // Stands in for the running app: the helper must wait until it exits.
        // Reaped as soon as it exits (an unreaped zombie would still answer `kill -0`).
        let mut old_app = Command::new("/bin/sleep").arg("1").spawn().unwrap();
        let old_pid = old_app.id();
        let reaper = std::thread::spawn(move || old_app.wait());
        let started = Instant::now();
        let ok = run_helper(old_pid, &target, &staged, &backup, &log, &launcher(&dir));
        let _ = reaper.join();
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        kill_bundle(&target);
        assert!(ok, "helper failed: {log_text}");
        assert!(started.elapsed() >= Duration::from_millis(900), "swapped before the app quit");
        assert_eq!(version_of(&target).as_deref(), Some("1.1.0"));
        assert!(!staged.exists() && !backup.exists(), "temporary bundles cleaned up");
        assert!(!dir.join("helper.sh").exists(), "swap helper script must unlink itself on exit");
        assert!(log_text.contains("update complete"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_version_that_wont_start_is_rolled_back() {
        let dir = tmp("rollback");
        let target = fake_app(&dir, "MetroDeck", "1.0.0", "sleep 30");
        let staged = fake_app(&dir, ".MetroDeck-update", "1.1.0", "exit 1");
        sign_fake_app(&staged);
        let backup = dir.join(".MetroDeck-previous.app");
        let log = dir.join("update.log");
        let ok = run_helper(999_999, &target, &staged, &backup, &log, &launcher(&dir));
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        std::thread::sleep(Duration::from_millis(300));
        let old_running = Command::new("/usr/bin/pgrep")
            .arg("-f")
            .arg(format!("{}/Contents/MacOS/", target.display()))
            .status()
            .unwrap()
            .success();
        kill_bundle(&target);
        assert!(!ok, "rollback must report failure");
        assert_eq!(version_of(&target).as_deref(), Some("1.0.0"), "old app restored: {log_text}");
        assert!(old_running, "old app relaunched after rollback");
        assert!(log_text.contains("rolling back"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn swap_rejects_unsigned_or_tampered_staged_bundle_before_swap() {
        let dir = tmp("tampered");
        let target = fake_app(&dir, "MetroDeck", "1.0.0", "sleep 30");
        let staged = fake_app(&dir, ".MetroDeck-update", "1.1.0", "sleep 30");
        // Intentionally left unsigned to simulate pre-swap tampering
        let backup = dir.join(".MetroDeck-previous.app");
        let log = dir.join("update.log");
        let ok = run_helper(999_999, &target, &staged, &backup, &log, &launcher(&dir));
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        assert!(!ok, "unsigned staged bundle must fail pre-swap codesign re-verification");
        assert_eq!(version_of(&target).as_deref(), Some("1.0.0"), "installed app must remain untouched");
        assert!(!staged.exists(), "rejected staged bundle must be removed");
        assert!(!dir.join("helper.sh").exists(), "swap helper script must unlink itself on exit");
        assert!(log_text.contains("pre-swap codesign verification"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prepare_copies_and_checks_the_app_from_a_dmg() {
        let dir = tmp("prepare");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fake_app(&src, "MetroDeck", "1.1.0", "sleep 30");
        let installed_dir = dir.join("Applications");
        fs::create_dir_all(&installed_dir).unwrap();
        let target = fake_app(&installed_dir, "MetroDeck", "1.0.0", "sleep 30");
        let dmg = dir.join("update.dmg");
        let made = Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-fs", "HFS+", "-format", "UDZO", "-srcfolder"])
            .arg(&src)
            .arg(&dmg)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("hdiutil unavailable here; skipping");
            return;
        }
        // Unsigned fake apps fail the signature check: proves it is enforced and cleaned up.
        let err = prepare(&dmg, &target, "1.1.0", "t1").unwrap_err();
        assert!(err.contains("signature"), "{err}");
        assert!(!installed_dir.join(".MetroDeck-update-t1.app").exists());
        // Wrong version is refused before the signature is even considered.
        let err = prepare(&dmg, &target, "9.9.9", "t2").unwrap_err();
        assert!(err.contains("expected 9.9.9"), "{err}");
        assert_eq!(version_of(&target).as_deref(), Some("1.0.0"), "installed app untouched");
        let _ = fs::remove_dir_all(dir);
    }
}
