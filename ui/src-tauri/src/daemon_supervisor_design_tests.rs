//! Design invariants for how the desktop app owns MetroDeck Core (`metrodeck-daemon`).
//!
//! Every test here pins a failure that shipped once (or nearly did). If one fails, the
//! design changed: update the test only as part of a deliberate, reviewed design change.
//!
//! | Failure                                                     | Guarded by                          |
//! |-------------------------------------------------------------|-------------------------------------|
//! | macOS "app is damaged" (bundle never signed)                | `bundle_is_signed_on_macos`         |
//! | Installer shipped without the daemon ("waiting for daemon") | `every_desktop_installer_ships_core`|
//! | Credentials resolved to `/data/...` for Finder launches     | `daemon_args_pin_absolute_dirs`     |
//! | Self-updater would rewrite the signed app bundle            | `installed_core_is_outside_bundle`  |
//! | Build timestamp parsed as version (update loop)             | `version_*` tests                   |
//! | Newer app didn't upgrade / older app downgraded Core        | `install_from_*` tests              |
//! | Quit left Core running / killed unrelated daemons           | `stop_*` / `shutdown_*` tests       |
//! | Host mode restart loops or lost the updater's restart      | `*_host_service_*` tests            |
//! | Supervisor IPC blocked the UI thread                        | `slow_commands_are_async`           |
//! | Client attached to a remote still spawned a local daemon    | `supervises_own_daemon_*` tests     |

use super::desktop::*;
use super::DaemonSupervisorConfig;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

const SUPERVISOR_SRC: &str = include_str!("daemon_supervisor.rs");
const LIB_SRC: &str = include_str!("lib.rs");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const TAURI_MACOS_CONF: &str = include_str!("../tauri.macos.conf.json");
const TAURI_LINUX_CONF: &str = include_str!("../tauri.linux.conf.json");
const CARGO_TOML: &str = include_str!("../Cargo.toml");
const CI_WORKFLOW: &str = include_str!("../../../.github/workflows/ci-release.yml");
const WIN_INSTALLER_SRC: &str = include_str!("../../win-installer/src/main.rs");

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Tests that change HOME/XDG must not run concurrently.
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct TempHome {
    dir: PathBuf,
    saved: Vec<(&'static str, Option<String>)>,
    _guard: MutexGuard<'static, ()>,
}

impl TempHome {
    fn new(name: &str) -> Self {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("md-sup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let keys = ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "LOCALAPPDATA", "APPDATA"];
        let saved = keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
        std::env::set_var("HOME", &dir);
        std::env::remove_var("XDG_DATA_HOME");
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("LOCALAPPDATA", dir.join("AppData/Local"));
        std::env::set_var("APPDATA", dir.join("AppData/Roaming"));
        TempHome { dir, saved, _guard: guard }
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A fake `metrodeck-daemon` that only answers `--version`.
#[cfg(unix)]
fn fake_daemon(path: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    fs::write(
        &tmp,
        format!("#!/bin/sh\necho \"metrodeck-daemon {version} (test build)\"\n"),
    )
    .unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&tmp, path).unwrap();
}

/// A long-running process whose argv[0] is `path`, so it matches the supervisor's
/// executable-path based process matching exactly like a real daemon. It is a copy of this
/// test binary running only `sleeper_process` (macOS kills copied system binaries).
#[cfg(unix)]
fn spawn_long_running_at(path: &Path) -> Child {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    fs::copy(std::env::current_exe().unwrap(), &tmp).unwrap();
    fs::rename(&tmp, path).unwrap();

    // On Linux, a parallel test thread calling `fork()` while `fs::copy()` holds a write fd
    // briefly inherits that `O_CLOEXEC` fd until the sibling child finishes `execve()`, causing
    // a transient `ETXTBSY` (errno 26) if we `execve(path)` in that microsecond window.
    let mut last_err = None;
    for _ in 0..20 {
        match Command::new(path)
            .args(["--ignored", "--exact", "daemon_supervisor::design_tests::sleeper_process", "--nocapture"])
            .env("MD_TEST_SLEEPER", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => return child,
            Err(err) if err.raw_os_error() == Some(26) => {
                last_err = Some(err);
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => panic!("failed to spawn test sleeper at {}: {err}", path.display()),
        }
    }
    panic!(
        "failed to spawn test sleeper at {} after ETXTBSY retries: {:?}",
        path.display(),
        last_err
    );
}

/// Not a test: the body of `spawn_long_running_at`'s child process.
#[test]
#[ignore]
fn sleeper_process() {
    if std::env::var_os("MD_TEST_SLEEPER").is_some() {
        thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(unix)]
/// True when `child` is still running after a settling window.
///
/// Used for the "must KEEP running" assertions, where waiting a fixed moment and then looking
/// is exactly the right question.
fn is_alive(child: &mut Child) -> bool {
    thread::sleep(Duration::from_millis(600));
    matches!(child.try_wait(), Ok(None))
}

/// True when `child` exits within `timeout`.
///
/// Used for the "must STOP" assertions. Sampling once after a fixed sleep made those flaky:
/// shutdown is not instantaneous, so on a loaded CI runner a process that was on its way out
/// still looked alive at the 600ms mark and the test failed. Poll until it actually exits.
fn exits_within(child: &mut Child, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => return false,
            // Already reaped, or the handle is unusable: either way it is not running.
            Err(_) => return true,
        }
    }
}

/// How long a stop is allowed to take before we call it a failure rather than slowness.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("valid JSON config")
}

// ---------------------------------------------------------------------------
// Packaging: every installer ships a signed, runnable Core
// ---------------------------------------------------------------------------

#[test]
fn bundle_is_signed_on_macos() {
    // Without a bundle signing identity Tauri leaves only the linker's ad-hoc signature on
    // the executable; Gatekeeper then reports the downloaded app as "damaged".
    let conf = json(TAURI_CONF);
    let identity = conf["bundle"]["macOS"]["signingIdentity"].as_str().unwrap_or("");
    assert!(
        !identity.trim().is_empty(),
        "bundle.macOS.signingIdentity must be set (\"-\" for ad-hoc, or a Developer ID)"
    );
    assert_eq!(conf["bundle"]["macOS"]["hardenedRuntime"], true, "notarization needs hardened runtime");
    assert!(
        CI_WORKFLOW.contains("codesign --verify --deep --strict"),
        "CI must verify the shipped app's signature"
    );
    assert!(
        CI_WORKFLOW.contains("hdiutil attach"),
        "CI must verify the app inside the shipped DMG, not an intermediate build folder"
    );
}

#[test]
fn every_desktop_installer_ships_core() {
    let sidecar = serde_json::json!(["binaries/metrodeck-daemon"]);
    for (name, conf) in [("macos", TAURI_MACOS_CONF), ("linux", TAURI_LINUX_CONF)] {
        assert_eq!(
            json(conf)["bundle"]["externalBin"],
            sidecar,
            "tauri.{name}.conf.json must bundle the Core daemon sidecar"
        );
    }
    // The sidecar file name must match what the supervisor looks for next to the app exe.
    assert!(DAEMON_EXE.starts_with("metrodeck-daemon"));
    assert!(
        WIN_INSTALLER_SRC.contains("const DAEMON_EXE_NAME: &str = \"metrodeck-daemon.exe\";"),
        "Windows installer must install metrodeck-daemon.exe next to MetroDeck.exe"
    );
    for needle in [
        "prepare-daemon-sidecar.sh ${{ matrix.triple }}",
        "METRODECK_DAEMON_PAYLOAD_GZ",
        "Contents/MacOS/metrodeck-daemon",
        "Verify Linux packages ship Core",
        "Verify Windows installer ships Core",
    ] {
        assert!(CI_WORKFLOW.contains(needle), "CI release workflow lost: {needle}");
    }
}

#[test]
fn releases_publish_only_from_new_version_tags() {
    // A main merge once re-published new installers under an already released version.
    // Releases now publish ONLY when a commit on main advances all manifests to a strictly newer
    // unreleased version (cut via cut-release.yml) OR from a new v* tag — never re-publishing an
    // existing version.
    for needle in [
        "elif [[ \"$GITHUB_REF\" == refs/tags/v* ]]; then",
        "elif [[ \"$EVENT_NAME\" == \"push\" && \"$GITHUB_REF\" == \"refs/heads/main\" ]]; then",
        "bash scripts/check-version-consistency.sh",
        "- name: Block version changes in pull requests",
        "Pull requests cannot bump or modify package versions",
        "- name: Release guard",
        "Versions are immutable",
        "needs.changes.outputs.deploy == 'true' &&",
        "--target \"${GIT_SHA}\"",
        "Cut & push release tag (if releasing from main)",
        // Refuse versions older than main or the last tag, and keep legacy tag version sync safe.
        "is older than the version on main",
        "is not newer than the latest version tag",
        "sync-release-version:",
        "pull-requests: write",
        "chore/release-v${VER}",
        "build-ui-android:",
        "apksigner\" verify",
    ] {
        assert!(CI_WORKFLOW.contains(needle), "release gating lost: {needle}");
    }
    assert_eq!(
        CI_WORKFLOW.matches("- name: Apply release version from tag").count(),
        6,
        "every build job must build with the tag's version"
    );
    assert_eq!(
        CI_WORKFLOW.matches("DEPLOY=\"true\"").count(),
        2,
        "only the new-version main branch and v* tag branch may set DEPLOY=true"
    );
}

#[test]
fn dmg_opens_as_branded_drag_to_install_window() {
    // Tauri skips the Finder layout step on CI unless told not to; the DMG then shipped
    // as a plain Finder window.
    let dmg = &json(TAURI_MACOS_CONF)["bundle"]["macOS"]["dmg"];
    assert!(dmg["background"].as_str().is_some_and(|p| !p.is_empty()), "DMG background image");
    for key in ["windowSize", "appPosition", "applicationFolderPosition"] {
        assert!(dmg[key].is_object(), "bundle.macOS.dmg.{key} must be set");
    }
    for needle in [
        "TAURI_BUNDLER_DMG_IGNORE_CI: \"true\"",
        "DMG has no .DS_Store",
        // Bounded even on release builds, which also wait for Apple notarization.
        "timeout-minutes: ${{ needs.changes.outputs.is_release == 'true' && 120 || 30 }}",
    ] {
        assert!(CI_WORKFLOW.contains(needle), "DMG layout CI guard lost: {needle}");
    }
}

#[test]
fn every_ci_job_has_explicit_timeout() {
    // Without a job-level timeout-minutes, GitHub defaults to 360m (6h), so a single
    // wedged runner holds the `main` concurrency lock for hours.
    let mut in_jobs = false;
    let mut current_job: Option<String> = None;
    let mut has_timeout = false;
    let mut missing = Vec::new();

    for line in CI_WORKFLOW.lines() {
        if !in_jobs {
            if line == "jobs:" {
                in_jobs = true;
            }
            continue;
        }
        if !line.starts_with(' ') && !line.trim().is_empty() && !line.starts_with('#') {
            break;
        }
        if line.starts_with("  ")
            && !line.starts_with("   ")
            && line.trim_end().ends_with(':')
            && !line.trim_start().starts_with('#')
        {
            if let Some(job) = current_job.take() {
                if !has_timeout {
                    missing.push(job);
                }
            }
            current_job = Some(line.trim().trim_end_matches(':').to_string());
            has_timeout = false;
        } else if line.starts_with("    timeout-minutes:") {
            has_timeout = true;
        }
    }
    if let Some(job) = current_job {
        if !has_timeout {
            missing.push(job);
        }
    }
    assert!(
        missing.is_empty(),
        "every job in .github/workflows/ci-release.yml must declare job-level timeout-minutes; missing: {missing:?}"
    );
}

#[test]
fn windows_host_mode_task_name_matches_installer() {
    // The uninstaller deletes the Host mode task by name; a rename would orphan it.
    let expected = format!(
        "const HOST_MODE_TASK: &str = \"{}\";",
        WINDOWS_TASK.replace('\\', "\\\\")
    );
    assert!(WIN_INSTALLER_SRC.contains(&expected), "installer must use task name {WINDOWS_TASK}");
}

#[test]
fn tray_icon_feature_is_enabled() {
    assert!(CARGO_TOML.contains("\"tray-icon\""), "menu bar / tray status icon needs tauri/tray-icon");
}

// ---------------------------------------------------------------------------
// Where Core lives and how it is launched
// ---------------------------------------------------------------------------

#[test]
fn daemon_args_pin_absolute_dirs() {
    // Apps opened from Finder run with cwd "/"; any relative data path breaks.
    let home = TempHome::new("args");
    let args = daemon_args(&DaemonSupervisorConfig::default(), "127.0.0.1:8420");
    let value = |flag: &str| {
        let i = args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("missing {flag}"));
        PathBuf::from(&args[i + 1])
    };
    assert_eq!(args[..2], ["--bind".to_string(), "127.0.0.1:8420".to_string()]);
    let data = data_dir().unwrap();
    assert!(data.starts_with(&home.dir));
    for flag in ["--db", "--credentials-dir", "--workspaces-dir"] {
        let path = value(flag);
        assert!(path.is_absolute(), "{flag} must be absolute, got {}", path.display());
        assert!(path.starts_with(&data), "{flag} must live in the app data dir");
    }
    assert!(value("--credentials-dir").is_dir() && value("--workspaces-dir").is_dir());
}

#[cfg(unix)]
#[test]
fn existing_database_location_is_unchanged() {
    // Moving the data dir would strand every existing user's database.
    let home = TempHome::new("dbloc");
    assert_eq!(data_dir().unwrap(), home.dir.join(".local/share/metrodeck"));
}

#[test]
fn installed_core_is_outside_bundle() {
    // The daemon's self-updater replaces its own executable; doing that inside a signed
    // .app breaks the signature ("damaged") and Program Files / /Applications may be read-only.
    let _home = TempHome::new("installed");
    let installed = installed_binary_path().expect("installed path on every desktop OS");
    assert_eq!(installed.parent().unwrap(), data_dir().unwrap().join("bin"));
    assert_eq!(installed.file_name().unwrap(), DAEMON_EXE);
    let s = installed.to_string_lossy();
    assert!(!s.contains(".app/") && !s.contains("Program Files"), "must be user-writable: {s}");
}

// ---------------------------------------------------------------------------
// Versions and install / upgrade
// ---------------------------------------------------------------------------

#[test]
fn version_is_parsed_from_real_daemon_output() {
    let out = "metrodeck-daemon 0.2.2 (a9abfc77 main release aarch64-apple-darwin built 2026-12-05T02:45:21Z)";
    assert_eq!(parse_version_output(out).as_deref(), Some("0.2.2"));
}

#[test]
fn version_comparison_is_numeric() {
    assert!(version_newer("0.10.0", "0.9.9"));
    assert!(!version_newer("0.2.2", "0.2.2"));
    assert!(!version_newer("0.2.1", "0.2.2"));
}

#[cfg(unix)]
#[test]
fn install_from_installs_when_missing() {
    let home = TempHome::new("inst-missing");
    let bundled = home.dir.join("App/metrodeck-daemon");
    let target = home.dir.join("data/bin/metrodeck-daemon");
    fake_daemon(&bundled, "0.3.0");
    let res = install_from(&bundled, &target).unwrap();
    assert_eq!(res.action, "installed");
    assert_eq!(res.version.as_deref(), Some("0.3.0"));
    let out = Command::new(&target).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("0.3.0"), "installed copy runs");
}

#[cfg(unix)]
#[test]
fn install_from_upgrades_older_and_never_downgrades() {
    let home = TempHome::new("inst-upgrade");
    let bundled = home.dir.join("App/metrodeck-daemon");
    let target = home.dir.join("data/bin/metrodeck-daemon");
    fake_daemon(&bundled, "0.3.0");

    fake_daemon(&target, "0.2.9");
    assert_eq!(install_from(&bundled, &target).unwrap().action, "upgraded");
    assert!(fs::read_to_string(&target).unwrap().contains("0.3.0"));

    assert_eq!(install_from(&bundled, &target).unwrap().action, "up_to_date");

    // A newer Core installed by the self-updater must survive an older app's launch.
    fake_daemon(&target, "0.4.0");
    assert_eq!(install_from(&bundled, &target).unwrap().action, "up_to_date");
    assert!(fs::read_to_string(&target).unwrap().contains("0.4.0"), "never downgrade");
}

#[cfg(target_os = "macos")]
#[test]
fn install_from_clears_download_quarantine() {
    // A quarantined, non-notarized helper copied out of the bundle can be blocked on exec.
    let home = TempHome::new("inst-quarantine");
    let bundled = home.dir.join("App/metrodeck-daemon");
    let target = home.dir.join("data/bin/metrodeck-daemon");
    fake_daemon(&bundled, "0.3.0");
    let ok = Command::new("/usr/bin/xattr")
        .args(["-w", "com.apple.quarantine", "0081;00000000;Safari;"])
        .arg(&bundled)
        .status()
        .unwrap();
    assert!(ok.success());
    install_from(&bundled, &target).unwrap();
    let attr = Command::new("/usr/bin/xattr")
        .args(["-p", "com.apple.quarantine"])
        .arg(&target)
        .output()
        .unwrap();
    assert!(!attr.status.success(), "installed Core must not carry the quarantine flag");
}

// ---------------------------------------------------------------------------
// Lifecycle: quit stops Core, Host mode keeps it, never touch other daemons
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn stop_only_touches_app_managed_core() {
    let home = TempHome::new("stop");
    let mut managed = spawn_long_running_at(&installed_binary_path().unwrap());
    let mut foreign = spawn_long_running_at(&home.dir.join("elsewhere/metrodeck-daemon"));
    assert!(is_alive(&mut managed) && is_alive(&mut foreign));

    stop_app_managed(&DaemonSupervisorConfig::default());

    assert!(
        exits_within(&mut managed, SHUTDOWN_TIMEOUT),
        "app-managed Core must stop"
    );
    assert!(is_alive(&mut foreign), "a daemon the user started elsewhere must survive");
    let _ = foreign.kill();
}

#[cfg(unix)]
#[test]
fn shutdown_on_quit_respects_host_mode() {
    let _home = TempHome::new("shutdown");
    let mut core = spawn_long_running_at(&installed_binary_path().unwrap());

    save_config(&DaemonSupervisorConfig { host_mode: true, ..Default::default() }).unwrap();
    shutdown_owned_daemon();
    assert!(is_alive(&mut core), "Host mode: Core keeps running after the app quits");

    save_config(&DaemonSupervisorConfig { host_mode: false, ..Default::default() }).unwrap();
    shutdown_owned_daemon();
    assert!(
        exits_within(&mut core, SHUTDOWN_TIMEOUT),
        "default: quitting the app stops Core"
    );
}

#[cfg(unix)]
#[test]
fn shutdown_on_app_exit_respects_relaunch_skip_flag() {
    let _home = TempHome::new("shutdown-skip");
    let mut core = spawn_long_running_at(&installed_binary_path().unwrap());
    save_config(&DaemonSupervisorConfig { host_mode: false, ..Default::default() }).unwrap();

    super::set_skip_daemon_shutdown_on_exit(true);
    super::shutdown_on_app_exit();
    assert!(
        is_alive(&mut core),
        "relaunch handoff: shutdown_on_app_exit must not kill the incoming app's daemon when skip flag is set"
    );

    super::set_skip_daemon_shutdown_on_exit(false);
    super::shutdown_on_app_exit();
    assert!(
        exits_within(&mut core, SHUTDOWN_TIMEOUT),
        "normal exit after clearing skip flag must stop Core"
    );
}

#[test]
fn windows_host_service_kick_stops_existing_instance_before_run() {
    // Because the Windows Host-mode task uses <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>,
    // `kick_host_service` must end the running task and stop app-managed Core before `schtasks /Run`.
    let kick_start = SUPERVISOR_SRC
        .find("fn kick_host_service() -> bool")
        .expect("kick_host_service must exist");
    let kick_body = &SUPERVISOR_SRC[kick_start..kick_start + 1400];
    let end_pos = kick_body
        .find(r#"["/End", "/TN", WINDOWS_TASK]"#)
        .expect("Windows kick_host_service must call schtasks /End before /Run");
    let stop_pos = kick_body
        .find("stop_app_managed(&load_config_fast())")
        .expect("Windows kick_host_service must call stop_app_managed before /Run");
    let run_pos = kick_body
        .find(r#"["/Run", "/TN", WINDOWS_TASK]"#)
        .expect("Windows kick_host_service must call schtasks /Run");
    assert!(
        end_pos < run_pos && stop_pos < run_pos,
        "Windows kick_host_service must stop existing task/process before /Run"
    );
}

#[test]
fn quit_hook_is_wired_to_app_exit() {
    assert!(
        LIB_SRC.contains("tauri::RunEvent::Exit") && LIB_SRC.contains("shutdown_on_app_exit()"),
        "lib.rs must stop Core on RunEvent::Exit"
    );
}

#[test]
fn slow_commands_are_async() {
    // Sync Tauri commands run on the main thread: a multi-second daemon start froze the UI.
    for name in [
        "ensure_local_daemon",
        "restart_local_daemon",
        "check_daemon_update",
        "install_local_daemon",
        "set_daemon_host_mode",
        "stop_local_daemon",
    ] {
        assert!(
            SUPERVISOR_SRC.contains(&format!("pub async fn {name}(")),
            "#[tauri::command] {name} must be async (spawn_blocking)"
        );
    }
}

// ---------------------------------------------------------------------------
// Host mode service definitions
// ---------------------------------------------------------------------------

#[test]
fn macos_host_service_restarts_only_on_crash() {
    let args = vec!["--bind".to_string(), "127.0.0.1:8420".to_string(), "--db".to_string(), "/a&b/x.db".to_string()];
    let plist = launch_agent_plist("dev.metrodeck.daemon", "/Users/x/.local/share/metrodeck/bin/metrodeck-daemon", &args, "/w", "/l.log");
    let compact: String = plist.split_whitespace().collect();
    assert!(compact.contains("<key>RunAtLoad</key><true/>"), "starts at login");
    assert!(
        compact.contains("<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>"),
        "restart after crashes only; a clean exit (updater hand-over) must not race a second copy"
    );
    assert!(compact.contains("<key>AbandonProcessGroup</key><true/>"), "updater's restart helper must survive");
    assert!(plist.contains("<string>/a&amp;b/x.db</string>"), "paths are XML-escaped");
    #[cfg(target_os = "macos")]
    {
        let home = TempHome::new("plist");
        let path = home.dir.join("t.plist");
        fs::write(&path, &plist).unwrap();
        let lint = Command::new("plutil").arg("-lint").arg(&path).output().unwrap();
        assert!(lint.status.success(), "plist must be valid: {}", String::from_utf8_lossy(&lint.stdout));
    }
}

#[test]
fn linux_host_service_restarts_only_on_failure() {
    let unit = systemd_unit("/home/x/bin/metrodeck-daemon", &["--bind".into(), "127.0.0.1:8420".into()], "/w", "/l.log");
    assert!(unit.contains("Restart=on-failure"));
    assert!(unit.contains("KillMode=process"), "updater's restart helper and detached sessions must survive");
    assert!(unit.contains("TimeoutStopSec=10s"), "child processes must not stall daemon restarts for systemd's 90s default");
    assert!(unit.contains("WantedBy=default.target"), "starts at login");
    assert!(unit.contains("ExecStart=\"/home/x/bin/metrodeck-daemon\" \"--bind\" \"127.0.0.1:8420\""));
}

#[test]
fn windows_host_service_runs_at_logon_without_time_limit() {
    let xml = windows_task_xml(
        r"C:\Users\x\AppData\Local\MetroDeck\bin\metrodeck-daemon.exe",
        &["--db".into(), r"C:\Users\A & B\metrodeck.db".into()],
        r"C:\Users\x\AppData\Local\MetroDeck",
    );
    assert!(xml.contains("<LogonTrigger>"), "starts at logon");
    assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"), "default 72h limit would kill Core");
    assert!(xml.contains("<RestartOnFailure>"));
    assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
    assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
    assert!(xml.contains("&quot;C:\\Users\\A &amp; B\\metrodeck.db&quot;"), "spaced paths quoted & escaped");
}

/// Opt-in on developer machines; runs in CI on macOS where a GUI login session exists.
/// Real launchd, throwaway HOME, port 8434.
#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn host_mode_end_to_end_with_launchd() {
    let Ok(daemon) = std::env::var("MD_E2E_DAEMON") else {
        eprintln!("skipped: set MD_E2E_DAEMON to a metrodeck-daemon binary");
        return;
    };
    let uid = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap();
    let domain_ok = Command::new("launchctl")
        .args(["print", &format!("gui/{}", uid.trim())])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !domain_ok {
        eprintln!("skipped: no launchd GUI domain for this user");
        return;
    }
    let _home = TempHome::new("hostmode");
    let bin = installed_binary_path().unwrap();
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::copy(&daemon, &bin).unwrap();
    let cfg = DaemonSupervisorConfig { bind_addr: "127.0.0.1:8434".into(), ..Default::default() };
    let wait_up = |want: bool| {
        (0..80).any(|_| {
            thread::sleep(Duration::from_millis(250));
            probe_health(&cfg.bind_addr).0 == want
        })
    };
    let result = std::panic::catch_unwind(|| {
        install_host_service(&cfg).expect("enable Host mode");
        assert!(wait_up(true), "launchd started Core");
        let _ = Command::new("pkill").args(["-9", "-f", &bin.to_string_lossy()]).output();
        thread::sleep(Duration::from_millis(1200));
        assert!(wait_up(true), "launchd restarted Core after a crash");
    });
    remove_host_service();
    stop_app_managed(&cfg);
    assert!(wait_up(false), "Core stopped after Host mode off");
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A client pointed at another machine must not also run a daemon it never talks to.
///
/// The desktop still has its own daemon by default — that is the design — so the gate is narrow:
/// it only disengages when a remote is deliberately configured.
#[test]
fn supervises_own_daemon_unless_pointed_at_another_machine() {
    for remote in [
        "http://100.101.132.27:8420",
        "https://metrodeck.example.com",
        "http://192.168.50.189:8420",
        "sorrerserver:8420",
        "http://[2001:db8::1]:8420",
    ] {
        assert!(
            !super::supervises_own_daemon(Some(remote)),
            "{remote} is another machine; the app must not spawn a local daemon"
        );
    }
}

/// Loopback is this machine, and an empty field is not a configuration.
///
/// Both were worth pinning: reading `127.0.0.1` as remote would stop the app starting the very
/// daemon it is about to talk to, and treating a blank text field as a remote would silently
/// disable the local daemon for anyone who opened the setting and closed it again.
#[test]
fn supervises_own_daemon_for_loopback_and_unset() {
    for same_machine in [
        None,
        Some(""),
        Some("   "),
        Some("http://127.0.0.1:8420"),
        Some("http://localhost:8420"),
        Some("https://LOCALHOST:9000"),
        Some("http://[::1]:8420"),
        Some("[::1]"),
        Some("127.0.0.1"),
    ] {
        assert!(
            super::supervises_own_daemon(same_machine),
            "{same_machine:?} is this machine; the app owns its daemon"
        );
    }
}
