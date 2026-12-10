#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

const INSTALLER_HTML: &str = include_str!("installer.html");
const EMBEDDED_PAYLOAD_GZ: &[u8] = include_bytes!(env!("METRODECK_EMBED_PAYLOAD"));
const EMBEDDED_DAEMON_GZ: &[u8] = include_bytes!(env!("METRODECK_EMBED_DAEMON_PAYLOAD"));
const APP_VERSION: &str = env!("METRODECK_APP_VERSION");

const APP_NAME: &str = "MetroDeck";
const PUBLISHER: &str = "AlwaysOverScope";
const MAIN_EXE_NAME: &str = "MetroDeck.exe";
const DAEMON_EXE_NAME: &str = "metrodeck-daemon.exe";
const INSTALL_MANIFEST_NAME: &str = ".metrodeck-install-manifest";
/// Task Scheduler task the app creates for Host mode (see daemon_supervisor.rs).
#[cfg_attr(not(windows), allow(dead_code))]
const HOST_MODE_TASK: &str = "MetroDeck\\Core";

#[cfg_attr(not(windows), allow(dead_code))]
fn system32_exe(rel: &str) -> PathBuf {
    let root = env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(rel)
}

fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

#[derive(Debug, Clone)]
enum UserEvent {
    Ready,
    Progress { pct: u8, text: String },
    Done { mode: &'static str },
    Error(String),
    Drag,
    Close,
    Launch,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum IpcCommand {
    Ready,
    Drag,
    Close,
    Launch,
    Install {
        #[serde(default = "default_true")]
        desktop_shortcut: bool,
    },
    Uninstall,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
struct InitInfo {
    version: String,
    install_dir: String,
    already_installed: bool,
    uninstall_mode: bool,
}

fn default_install_dir() -> PathBuf {
    if let Ok(local) = env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join(APP_NAME);
        }
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join(APP_NAME);
        }
    }
    PathBuf::from(r"C:\MetroDeck")
}

fn validate_install_dir_path(install_dir: &Path) -> Result<String, String> {
    let raw = install_dir
        .to_str()
        .ok_or_else(|| "Install directory path is not valid UTF-8".to_string())?
        .trim();
    let stripped = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(raw);
    if stripped.is_empty() || stripped.len() > 240 {
        return Err("Install directory path is empty or too long".to_string());
    }
    if stripped.starts_with(r"\\") || stripped.starts_with("//") {
        return Err("UNC network paths are not permitted for install directory".to_string());
    }
    if !stripped.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, ' ' | '\\' | '/' | ':' | '.' | '-' | '_')
    }) {
        return Err(
            "Install directory contains disallowed characters or shell metacharacters".to_string(),
        );
    }
    // Only allow a single drive-letter colon at index 1 (e.g. C:\...)
    let bytes = stripped.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return Err("Install directory must be an absolute Windows drive path".to_string());
    }
    if stripped[2..].contains(':') {
        return Err("Install directory contains unexpected ':' character".to_string());
    }
    let after_drive = &stripped[2..];
    if !after_drive.starts_with('\\') && !after_drive.starts_with('/') {
        return Err("Install directory must have a path separator after drive prefix".to_string());
    }
    let segments: Vec<&str> = after_drive
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return Err("Refusing to use a drive root directory".to_string());
    }
    if segments.iter().any(|s| *s == "." || *s == "..") {
        return Err("Path traversal segments are not permitted in install directory".to_string());
    }
    let top = segments[0].to_ascii_lowercase();
    if matches!(
        top.as_str(),
        "windows" | "system32" | "boot" | "recovery" | "$recycle.bin" | "perflogs"
    ) {
        return Err(format!(
            "Refusing to use protected system directory '{stripped}'"
        ));
    }
    if segments.len() == 1 && top != "metrodeck" {
        return Err(format!(
            "Refusing to use top-level directory '{stripped}'"
        ));
    }
    if segments.len() == 2 && top == "users" {
        return Err(format!(
            "Refusing to use user profile root '{stripped}'"
        ));
    }
    if is_reparse_or_symlink(install_dir) {
        return Err(format!(
            "Refusing to use reparse point / junction / symlink '{stripped}'"
        ));
    }
    let normalized = format!("{}:\\{}", (bytes[0] as char).to_ascii_uppercase(), segments.join("\\"));
    Ok(normalized)
}

fn validate_install_dir_for_cleanup(install_dir: &Path) -> Result<String, String> {
    let normalized = validate_install_dir_path(install_dir)?;
    let final_is_metrodeck = normalized
        .rsplit('\\')
        .next()
        .is_some_and(|seg| seg.eq_ignore_ascii_case("metrodeck"));
    let has_install_marker = install_dir.join(INSTALL_MANIFEST_NAME).is_file()
        || install_dir.join(MAIN_EXE_NAME).is_file();
    if !final_is_metrodeck && !has_install_marker {
        return Err(format!(
            "Refusing to clean up '{normalized}': directory must be named MetroDeck or contain a MetroDeck install marker"
        ));
    }
    Ok(normalized)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn encode_powershell_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn build_self_cleanup_ps_script(safe_dir: &str) -> String {
    let uninstall_exe = format!(r"{safe_dir}\uninstall.exe");
    let manifest_file = format!(r"{safe_dir}\{INSTALL_MANIFEST_NAME}");
    let bin_dir = format!(r"{safe_dir}\bin");
    format!(
        "Start-Sleep -Seconds 3; \
         $it = Get-Item -LiteralPath '{safe_dir}' -Force -ErrorAction SilentlyContinue; \
         if ($it -and -not ($it.Attributes -band [IO.FileAttributes]::ReparsePoint)) {{ \
           Remove-Item -LiteralPath '{uninstall_exe}' -Force -ErrorAction SilentlyContinue; \
           Remove-Item -LiteralPath '{manifest_file}' -Force -ErrorAction SilentlyContinue; \
           try {{ \
             $b = Get-Item -LiteralPath '{bin_dir}' -Force -ErrorAction SilentlyContinue; \
             if ($b -and -not ($b.Attributes -band [IO.FileAttributes]::ReparsePoint)) {{ \
               [IO.Directory]::Delete('{bin_dir}', $false) \
             }} \
           }} catch {{}}; \
           try {{ [IO.Directory]::Delete('{safe_dir}', $false) }} catch {{}} \
         }}"
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn format_uninstall_registry_commands(install_dir: &Path, uninstall_exe: &Path) -> (String, String) {
    let uninstall_cmd = format!(
        "\"{}\" --uninstall /D=\"{}\"",
        uninstall_exe.display(),
        install_dir.display()
    );
    let quiet_cmd = format!(
        "\"{}\" --uninstall /S /D=\"{}\"",
        uninstall_exe.display(),
        install_dir.display()
    );
    (uninstall_cmd, quiet_cmd)
}

fn parse_custom_dir(args: &[String], uninstall_mode: bool) -> Result<Option<PathBuf>, String> {
    for arg in args {
        if let Some(rest) = arg.strip_prefix("/D=").or_else(|| arg.strip_prefix("/d=")) {
            let trimmed = rest.trim().trim_matches('"');
            if trimmed.is_empty() {
                return Err("Install directory argument '/D=' must not be empty".to_string());
            }
            let validated = if uninstall_mode {
                validate_install_dir_for_cleanup(Path::new(trimmed))?
            } else {
                validate_install_dir_path(Path::new(trimmed))?
            };
            return Ok(Some(PathBuf::from(validated)));
        }
    }
    Ok(None)
}

fn start_menu_shortcut_path() -> Option<PathBuf> {
    let appdata = env::var("APPDATA").ok()?;
    if appdata.trim().is_empty() {
        return None;
    }
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join(format!("{APP_NAME}.lnk")),
    )
}

fn desktop_shortcut_path() -> Option<PathBuf> {
    let profile = env::var("USERPROFILE").ok()?;
    if profile.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(profile).join("Desktop").join(format!("{APP_NAME}.lnk")))
}

fn extract_gzip_binary(gz_bytes: &[u8], dest: &Path, label: &str) -> Result<usize, String> {
    if is_reparse_or_symlink(dest) {
        return Err(format!(
            "Refusing to overwrite symlink or reparse point: {}",
            dest.display()
        ));
    }
    let tmp = dest.with_extension("exe.new");
    if is_reparse_or_symlink(&tmp) {
        return Err(format!(
            "Refusing to write through symlink or reparse point: {}",
            tmp.display()
        ));
    }
    let mut decoder = GzDecoder::new(gz_bytes);
    let mut bytes = Vec::with_capacity(18 * 1024 * 1024);
    decoder
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Failed to decompress {label} binary: {e}"))?;
    if bytes.is_empty() {
        return Err(format!("Decompressed {label} binary was empty"));
    }
    fs::write(&tmp, &bytes).map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
    if is_reparse_or_symlink(dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Refusing to overwrite symlink or reparse point: {}",
            dest.display()
        ));
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&tmp, dest).map_err(|e| format!("Failed activating {}: {e}", dest.display()))?;
    Ok(bytes.len())
}

fn install_payloads(
    install_dir: &Path,
    app_gz: &[u8],
    daemon_gz: &[u8],
    mut on_progress: impl FnMut(u8, &str),
) -> Result<u64, String> {
    if app_gz.is_empty() {
        return Err("Installer payload is empty (dev build without METRODECK_PAYLOAD_GZ).".into());
    }
    if is_reparse_or_symlink(install_dir) {
        return Err("Refusing to install into a symlink or NTFS junction directory".into());
    }
    fs::create_dir_all(install_dir)
        .map_err(|e| format!("Could not create {}: {e}", install_dir.display()))?;
    if is_reparse_or_symlink(install_dir) {
        return Err("Refusing to install into a symlink or NTFS junction directory".into());
    }

    on_progress(42, "Extracting MetroDeck...");
    let main_exe = install_dir.join(MAIN_EXE_NAME);
    let mut total_bytes = extract_gzip_binary(app_gz, &main_exe, "MetroDeck")? as u64;

    if !daemon_gz.is_empty() {
        on_progress(60, "Extracting MetroDeck Core daemon...");
        let daemon_exe = install_dir.join(DAEMON_EXE_NAME);
        total_bytes += extract_gzip_binary(daemon_gz, &daemon_exe, "MetroDeck Core")? as u64;
    }

    let manifest_path = install_dir.join(INSTALL_MANIFEST_NAME);
    if is_reparse_or_symlink(&manifest_path) {
        return Err(format!(
            "Refusing to overwrite symlink or reparse point: {}",
            manifest_path.display()
        ));
    }
    let _ = fs::write(
        &manifest_path,
        format!("app={APP_NAME}\nversion={APP_VERSION}\n"),
    );

    Ok(total_bytes)
}

fn perform_install(
    install_dir: &Path,
    desktop_shortcut: bool,
    mut on_progress: impl FnMut(u8, &str),
) -> Result<(), String> {
    if EMBEDDED_PAYLOAD_GZ.is_empty() {
        return Err("Installer payload is empty (dev build without METRODECK_PAYLOAD_GZ).".into());
    }
    if is_reparse_or_symlink(install_dir) {
        return Err("Refusing to install into a symlink or NTFS junction directory".into());
    }

    on_progress(10, "Checking running instances...");
    #[cfg(windows)]
    win_impl::terminate_running_instances();

    on_progress(25, "Preparing install folder...");
    let total_bytes = install_payloads(
        install_dir,
        EMBEDDED_PAYLOAD_GZ,
        EMBEDDED_DAEMON_GZ,
        &mut on_progress,
    )?;
    let main_exe = install_dir.join(MAIN_EXE_NAME);

    on_progress(72, "Installing uninstaller...");
    let uninstall_exe = install_dir.join("uninstall.exe");
    if is_reparse_or_symlink(&uninstall_exe) {
        return Err(format!(
            "Refusing to overwrite symlink or reparse point: {}",
            uninstall_exe.display()
        ));
    }
    if let Ok(cur_exe) = env::current_exe() {
        if cur_exe != uninstall_exe {
            let _ = fs::copy(&cur_exe, &uninstall_exe);
        }
    }

    on_progress(86, "Creating shortcuts...");
    #[cfg(windows)]
    {
        if let Some(sm) = start_menu_shortcut_path() {
            if let Some(parent) = sm.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = win_impl::create_shortcut(
                &main_exe,
                install_dir,
                &sm,
                "MetroDeck — AI Agents & Homelabs",
            );
        }
        if desktop_shortcut {
            if let Some(desk) = desktop_shortcut_path() {
                let _ = win_impl::create_shortcut(
                    &main_exe,
                    install_dir,
                    &desk,
                    "MetroDeck — AI Agents & Homelabs",
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = desktop_shortcut;

    on_progress(95, "Registering MetroDeck...");
    #[cfg(windows)]
    {
        let est_kb = (total_bytes / 1024).max(1) as u32;
        win_impl::write_uninstall_registry(install_dir, &main_exe, &uninstall_exe, est_kb)?;
    }
    #[cfg(not(windows))]
    let _ = (total_bytes, main_exe);

    on_progress(100, "MetroDeck is ready");
    Ok(())
}

fn perform_uninstall(
    install_dir: &Path,
    mut on_progress: impl FnMut(u8, &str),
) -> Result<(), String> {
    on_progress(15, "Closing MetroDeck...");
    #[cfg(windows)]
    win_impl::terminate_running_instances();

    on_progress(45, "Removing shortcuts...");
    if let Some(sm) = start_menu_shortcut_path() {
        let _ = fs::remove_file(sm);
    }
    if let Some(desk) = desktop_shortcut_path() {
        let _ = fs::remove_file(desk);
    }

    on_progress(60, "Removing Host mode task...");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        for args in [vec!["/End", "/TN", HOST_MODE_TASK], vec!["/Delete", "/TN", HOST_MODE_TASK, "/F"]] {
            let _ = Command::new(system32_exe("schtasks.exe"))
                .args(args)
                .creation_flags(0x0800_0000)
                .output();
        }
    }

    if is_reparse_or_symlink(install_dir) {
        return Err("Refusing to uninstall from a symlink or NTFS junction directory".into());
    }
    validate_install_dir_for_cleanup(install_dir)?;

    on_progress(70, "Removing application files...");
    let _ = fs::remove_file(install_dir.join(MAIN_EXE_NAME));
    let _ = fs::remove_file(install_dir.join(DAEMON_EXE_NAME));
    let _ = fs::remove_file(install_dir.join(INSTALL_MANIFEST_NAME));
    // App-managed copy of Core (data, vaults and projects stay untouched).
    let bin_dir = install_dir.join("bin");
    if !is_reparse_or_symlink(&bin_dir) {
        let _ = fs::remove_file(bin_dir.join(DAEMON_EXE_NAME));
        let _ = fs::remove_dir(&bin_dir);
    }

    on_progress(90, "Cleaning Windows app registry...");
    #[cfg(windows)]
    win_impl::remove_uninstall_registry();

    // Remove install_dir non-recursively ONLY if empty (and schedule self-cleanup of uninstall.exe).
    // User data (metrodeck.db, credentials/, workspaces/) is preserved.
    let _ = fs::remove_dir(install_dir);
    #[cfg(windows)]
    win_impl::schedule_self_cleanup(install_dir);

    on_progress(100, "Uninstall complete");
    Ok(())
}

fn launch_installed_app(install_dir: &Path) {
    let exe = install_dir.join(MAIN_EXE_NAME);
    if exe.is_file() {
        let _ = Command::new(&exe).current_dir(install_dir).spawn();
    }
}

fn parse_cli_flags(args: &[String]) -> (bool, bool, bool) {
    let silent = args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("/S") || a.eq_ignore_ascii_case("--silent"));
    let uninstall_mode = args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--uninstall") || a.eq_ignore_ascii_case("/U"));
    let launch_after = args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--launch") || a.eq_ignore_ascii_case("/L"));
    (silent, uninstall_mode, launch_after)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let (silent, uninstall_mode, launch_after) = parse_cli_flags(&args);
    let install_dir = match parse_custom_dir(&args, uninstall_mode) {
        Ok(Some(dir)) => dir,
        Ok(None) => default_install_dir(),
        Err(err) => {
            eprintln!("MetroDeck Setup failed: invalid /D= directory: {err}");
            std::process::exit(1);
        }
    };

    if silent {
        if launch_after && !uninstall_mode {
            // Give an auto-updating MetroDeck.exe a brief moment to flush window state & exit cleanly
            // before terminate_running_instances() sweeps any lingering process.
            thread::sleep(std::time::Duration::from_millis(450));
        }
        let res = if uninstall_mode {
            perform_uninstall(&install_dir, |_, _| {})
        } else {
            perform_install(&install_dir, true, |_, _| {})
        };
        if let Err(e) = res {
            eprintln!("MetroDeck Setup failed: {e}");
            std::process::exit(1);
        }
        if launch_after && !uninstall_mode {
            launch_installed_app(&install_dir);
        }
        return;
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("MetroDeck Setup")
        .with_inner_size(LogicalSize::new(440.0, 412.0))
        .with_resizable(false)
        .with_decorations(false)
        .with_visible(false)
        .build(&event_loop)
        .expect("failed to create installer window");

    // Center window on primary monitor
    if let Some(monitor) = window.current_monitor().or_else(|| window.primary_monitor()) {
        let m_pos = monitor.position();
        let m_size = monitor.size();
        let w_size = window.outer_size();
        let x = m_pos.x + ((m_size.width as i32 - w_size.width as i32) / 2).max(0);
        let y = m_pos.y + ((m_size.height as i32 - w_size.height as i32) / 2).max(0);
        window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
    }

    #[cfg(windows)]
    win_impl::style_frameless_window(&window);

    let init_info = InitInfo {
        version: APP_VERSION.to_string(),
        install_dir: install_dir.to_string_lossy().into_owned(),
        already_installed: install_dir.join(MAIN_EXE_NAME).is_file(),
        uninstall_mode,
    };
    let init_json = serde_json::to_string(&init_info).unwrap_or_else(|_| "{}".into());

    let ipc_proxy = proxy.clone();
    let ipc_install_dir = install_dir.clone();
    let webview_data_dir =
        env::temp_dir().join(format!("metrodeck-setup-webview-{}", std::process::id()));
    let webview_cleanup_dir = webview_data_dir.clone();
    let _ = fs::create_dir_all(&webview_data_dir);
    let mut web_context = WebContext::new(Some(webview_data_dir));
    let mut webview = Some(
        WebViewBuilder::new_with_web_context(&mut web_context)
        .with_background_color((6, 6, 8, 255))
        .with_html(INSTALLER_HTML)
        .with_ipc_handler(move |req| {
            let body = req.body();
            let Ok(cmd) = serde_json::from_str::<IpcCommand>(body) else {
                return;
            };
            match cmd {
                IpcCommand::Ready => {
                    let _ = ipc_proxy.send_event(UserEvent::Ready);
                }
                IpcCommand::Drag => {
                    let _ = ipc_proxy.send_event(UserEvent::Drag);
                }
                IpcCommand::Close => {
                    let _ = ipc_proxy.send_event(UserEvent::Close);
                }
                IpcCommand::Launch => {
                    let _ = ipc_proxy.send_event(UserEvent::Launch);
                }
                IpcCommand::Install { desktop_shortcut } => {
                    let p = ipc_proxy.clone();
                    let dir = ipc_install_dir.clone();
                    thread::spawn(move || {
                        let res = perform_install(&dir, desktop_shortcut, |pct, text| {
                            let _ = p.send_event(UserEvent::Progress {
                                pct,
                                text: text.to_string(),
                            });
                        });
                        match res {
                            Ok(()) => {
                                let _ = p.send_event(UserEvent::Done { mode: "install" });
                            }
                            Err(err) => {
                                let _ = p.send_event(UserEvent::Error(err));
                            }
                        }
                    });
                }
                IpcCommand::Uninstall => {
                    let p = ipc_proxy.clone();
                    let dir = ipc_install_dir.clone();
                    thread::spawn(move || {
                        let res = perform_uninstall(&dir, |pct, text| {
                            let _ = p.send_event(UserEvent::Progress {
                                pct,
                                text: text.to_string(),
                            });
                        });
                        match res {
                            Ok(()) => {
                                let _ = p.send_event(UserEvent::Done { mode: "uninstall" });
                            }
                            Err(err) => {
                                let _ = p.send_event(UserEvent::Error(err));
                            }
                        }
                    });
                }
            }
        })
        .with_initialization_script(&format!(
            "window.addEventListener('DOMContentLoaded', () => {{ if (window.__METRODECK_INIT__) window.__METRODECK_INIT__({init_json}); }});"
        ))
        .build(&window)
        .expect("failed to initialize WebView2 installer UI"),
    );

    let init_json_for_ready = init_json.clone();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                drop(webview.take());
                let _ = fs::remove_dir_all(&webview_cleanup_dir);
            }
            Event::UserEvent(user_ev) => match user_ev {
                UserEvent::Ready => {
                    if let Some(wv) = webview.as_ref() {
                        let _ = wv.evaluate_script(&format!(
                            "window.__METRODECK_INIT__ && window.__METRODECK_INIT__({init_json_for_ready});"
                        ));
                    }
                    window.set_visible(true);
                    window.set_focus();
                }
                UserEvent::Drag => {
                    let _ = window.drag_window();
                }
                UserEvent::Close => {
                    *control_flow = ControlFlow::Exit;
                }
                UserEvent::Launch => {
                    launch_installed_app(&install_dir);
                    *control_flow = ControlFlow::Exit;
                }
                UserEvent::Progress { pct, text } => {
                    let text_js = serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".into());
                    if let Some(wv) = webview.as_ref() {
                        let _ = wv.evaluate_script(&format!(
                            "window.__METRODECK_PROGRESS__ && window.__METRODECK_PROGRESS__({pct}, {text_js});"
                        ));
                    }
                }
                UserEvent::Done { mode } => {
                    if let Some(wv) = webview.as_ref() {
                        let _ = wv.evaluate_script(&format!(
                            "window.__METRODECK_DONE__ && window.__METRODECK_DONE__(\"{mode}\");"
                        ));
                    }
                }
                UserEvent::Error(msg) => {
                    let msg_js = serde_json::to_string(&msg).unwrap_or_else(|_| "\"Error\"".into());
                    if let Some(wv) = webview.as_ref() {
                        let _ = wv.evaluate_script(&format!(
                            "window.__METRODECK_ERROR__ && window.__METRODECK_ERROR__({msg_js});"
                        ));
                    }
                }
            },
            _ => {}
        }
    });
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use tao::platform::windows::WindowExtWindows;
    use windows::core::{Interface, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::Win32::UI::WindowsAndMessaging::{
        LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
        WM_SETICON,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const UNINSTALL_REG_KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\MetroDeck";

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn style_frameless_window(window: &tao::window::Window) {
        let hwnd = HWND(window.hwnd() as *mut _);
        unsafe {
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &round as *const _ as *const _,
                std::mem::size_of_val(&round) as u32,
            );
            // Subtle OLED Ink border tint (COLORREF 0x00BBGGRR -> #282A36)
            let border_color: u32 = 0x0036_2A28;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border_color as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            // Set taskbar & Alt-Tab icons from the embedded IDI_ICON1 (resource id 1)
            if let Ok(hinst) = GetModuleHandleW(None) {
                let res_id = PCWSTR(1usize as *const u16);
                if let Ok(big) = LoadImageW(Some(hinst.into()), res_id, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED) {
                    let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
                }
                if let Ok(small) = LoadImageW(Some(hinst.into()), res_id, IMAGE_ICON, 16, 16, LR_SHARED) {
                    let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
                }
            }
        }
    }

    pub fn terminate_running_instances() {
        let targets = [
            MAIN_EXE_NAME.to_ascii_lowercase(),
            DAEMON_EXE_NAME.to_ascii_lowercase(),
        ];
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return;
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                    if targets.iter().any(|t| t == &name) {
                        if let Ok(proc_h) = OpenProcess(
                            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                            false,
                            entry.th32ProcessID,
                        ) {
                            let _ = TerminateProcess(proc_h, 0);
                            let _ = WaitForSingleObject(proc_h, 2000);
                            let _ = CloseHandle(proc_h);
                        }
                    }
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
    }

    pub fn create_shortcut(
        target: &Path,
        work_dir: &Path,
        lnk_path: &Path,
        description: &str,
    ) -> Result<(), String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let res = (|| -> Result<(), String> {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance ShellLink failed: {e}"))?;
                let target_w = to_wide(&target.to_string_lossy());
                let dir_w = to_wide(&work_dir.to_string_lossy());
                let desc_w = to_wide(description);
                let lnk_w = to_wide(&lnk_path.to_string_lossy());

                link.SetPath(PCWSTR(target_w.as_ptr()))
                    .map_err(|e| format!("SetPath failed: {e}"))?;
                link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))
                    .map_err(|e| format!("SetWorkingDirectory failed: {e}"))?;
                link.SetDescription(PCWSTR(desc_w.as_ptr()))
                    .map_err(|e| format!("SetDescription failed: {e}"))?;
                link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)
                    .map_err(|e| format!("SetIconLocation failed: {e}"))?;

                let persist: IPersistFile = link
                    .cast()
                    .map_err(|e| format!("cast IPersistFile failed: {e}"))?;
                persist
                    .Save(PCWSTR(lnk_w.as_ptr()), true)
                    .map_err(|e| format!("Save shortcut failed: {e}"))?;
                Ok(())
            })();
            CoUninitialize();
            res
        }
    }

    fn reg_set_sz(hkey: HKEY, name: &str, val: &str) -> Result<(), String> {
        let name_w = to_wide(name);
        let val_w = to_wide(val);
        let bytes = unsafe {
            std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2)
        };
        unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                Some(0),
                REG_SZ,
                Some(bytes),
            )
            .ok()
            .map_err(|e| format!("RegSetValueExW({name}) failed: {e}"))
        }
    }

    fn reg_set_dword(hkey: HKEY, name: &str, val: u32) -> Result<(), String> {
        let name_w = to_wide(name);
        let bytes = val.to_le_bytes();
        unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                Some(0),
                REG_DWORD,
                Some(&bytes),
            )
            .ok()
            .map_err(|e| format!("RegSetValueExW({name}) failed: {e}"))
        }
    }

    pub fn write_uninstall_registry(
        install_dir: &Path,
        main_exe: &Path,
        uninstall_exe: &Path,
        estimated_size_kb: u32,
    ) -> Result<(), String> {
        let key_w = to_wide(UNINSTALL_REG_KEY);
        let mut hkey = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                Some(0),
                PWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
            .ok()
            .map_err(|e| format!("RegCreateKeyExW failed: {e}"))?;
        }
        let (uninstall_cmd, quiet_cmd) =
            format_uninstall_registry_commands(install_dir, uninstall_exe);
        let res = (|| -> Result<(), String> {
            reg_set_sz(hkey, "DisplayName", APP_NAME)?;
            reg_set_sz(hkey, "DisplayVersion", APP_VERSION)?;
            reg_set_sz(hkey, "Publisher", PUBLISHER)?;
            reg_set_sz(hkey, "DisplayIcon", &main_exe.to_string_lossy())?;
            reg_set_sz(hkey, "InstallLocation", &install_dir.to_string_lossy())?;
            reg_set_sz(hkey, "UninstallString", &uninstall_cmd)?;
            reg_set_sz(hkey, "QuietUninstallString", &quiet_cmd)?;
            reg_set_dword(hkey, "EstimatedSize", estimated_size_kb)?;
            reg_set_dword(hkey, "NoModify", 1)?;
            reg_set_dword(hkey, "NoRepair", 1)?;
            Ok(())
        })();
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        res
    }

    pub fn remove_uninstall_registry() {
        let key_w = to_wide(UNINSTALL_REG_KEY);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key_w.as_ptr()));
        }
    }

    pub fn schedule_self_cleanup(install_dir: &Path) {
        if is_reparse_or_symlink(install_dir) {
            return;
        }
        let candidate = fs::canonicalize(install_dir).unwrap_or_else(|_| install_dir.to_path_buf());
        if is_reparse_or_symlink(&candidate) {
            return;
        }
        let Ok(safe_dir) = validate_install_dir_for_cleanup(&candidate) else {
            return;
        };
        // Avoid cmd.exe string interpolation AND never use `-Recurse` (which follows child NTFS
        // junctions in PowerShell 5.1 and would wipe user data like metrodeck.db / credentials/).
        let ps_script = build_self_cleanup_ps_script(&safe_dir);
        let encoded = encode_powershell_utf16le_base64(&ps_script);
        let _ = Command::new(system32_exe(r"WindowsPowerShell\v1.0\powershell.exe"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-EncodedCommand",
                &encoded,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn install_payloads_extracts_both_app_and_daemon_and_upgrades_cleanly() {
        let dir = env::temp_dir().join(format!("mdt-win-installer-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let app_v1 = gzip_bytes(b"MZ-metrodeck-app-v1");
        let daemon_v1 = gzip_bytes(b"MZ-metrodeck-daemon-v1");
        let total = install_payloads(&dir, &app_v1, &daemon_v1, |_, _| {})
            .expect("initial install should succeed");
        assert_eq!(total, (b"MZ-metrodeck-app-v1".len() + b"MZ-metrodeck-daemon-v1".len()) as u64);
        assert_eq!(fs::read(dir.join(MAIN_EXE_NAME)).unwrap(), b"MZ-metrodeck-app-v1");
        assert_eq!(fs::read(dir.join(DAEMON_EXE_NAME)).unwrap(), b"MZ-metrodeck-daemon-v1");

        // Upgrade in place overwrites both binaries cleanly
        let app_v2 = gzip_bytes(b"MZ-metrodeck-app-v2-upgraded");
        let daemon_v2 = gzip_bytes(b"MZ-metrodeck-daemon-v2-upgraded");
        install_payloads(&dir, &app_v2, &daemon_v2, |_, _| {})
            .expect("upgrade install should succeed");
        assert_eq!(
            fs::read(dir.join(MAIN_EXE_NAME)).unwrap(),
            b"MZ-metrodeck-app-v2-upgraded"
        );
        assert_eq!(
            fs::read(dir.join(DAEMON_EXE_NAME)).unwrap(),
            b"MZ-metrodeck-daemon-v2-upgraded"
        );

        // Empty app payload fails closed
        assert!(install_payloads(&dir, b"", &daemon_v2, |_, _| {}).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_dir_validation_blocks_shell_injection_roots_and_system_dirs() {
        // Legitimate install paths succeed
        assert_eq!(
            validate_install_dir_for_cleanup(Path::new(r"C:\Users\alice\AppData\Local\MetroDeck")).unwrap(),
            r"C:\Users\alice\AppData\Local\MetroDeck"
        );
        assert_eq!(
            validate_install_dir_for_cleanup(Path::new(r"D:\a\_temp\MetroDeck")).unwrap(),
            r"D:\a\_temp\MetroDeck"
        );
        assert_eq!(
            validate_install_dir_for_cleanup(Path::new(r"C:\MetroDeck")).unwrap(),
            r"C:\MetroDeck"
        );
        assert_eq!(
            validate_install_dir_for_cleanup(Path::new(r"\\?\C:\Users\alice\AppData\Local\MetroDeck")).unwrap(),
            r"C:\Users\alice\AppData\Local\MetroDeck"
        );

        // Shell injection payloads, system dirs, and unrelated user/program folders rejected
        for bad in [
            r#"C:\MetroDeck" & calc.exe"#,
            r"C:\MetroDeck & whoami",
            r"C:\MetroDeck | evil",
            r"C:\MetroDeck; evil",
            r"C:\MetroDeck%TEMP%",
            r"C:\MetroDeck`n",
            r"C:\MetroDeck' ; calc",
            r"C:\Users\alice\..\Windows",
            r"C:\",
            r"C:",
            r"C:\Windows",
            r"C:\Windows\System32",
            r"C:\Program Files",
            r"C:\Program Files\Common Files",
            r"C:\Users",
            r"C:\Users\alice",
            r"C:\Users\alice\Documents",
            r"D:\a\_temp\md-install",
            r"\\server\share\MetroDeck",
        ] {
            assert!(
                validate_install_dir_for_cleanup(Path::new(bad)).is_err(),
                "expected rejection for dangerous path: {bad}"
            );
        }

        // Fresh custom install paths (e.g. CI /D=D:\a\_temp\md-install) are accepted by
        // validate_install_dir_path even before the install manifest is written, while
        // destructive cleanup still requires a MetroDeck folder name or install marker.
        assert_eq!(
            validate_install_dir_path(Path::new(r"D:\a\_temp\md-install")).unwrap(),
            r"D:\a\_temp\md-install"
        );
        assert!(validate_install_dir_path(Path::new(r"C:\Windows\System32")).is_err());
        assert!(validate_install_dir_path(Path::new(r"C:\Users\alice")).is_err());
        assert!(validate_install_dir_path(Path::new(r"\\server\share\md-install")).is_err());

        // PowerShell UTF-16LE base64 helper produces valid encoding
        assert_eq!(encode_powershell_utf16le_base64("hi"), "aABpAA==");

        // Self-cleanup script must NEVER use -Recurse; only deletes installer files and empty dirs
        let ps = build_self_cleanup_ps_script(r"C:\Users\alice\AppData\Local\MetroDeck");
        assert!(
            !ps.to_ascii_lowercase().contains("-recurse"),
            "self-cleanup script must never use -Recurse: {ps}"
        );
        assert!(ps.contains(r"C:\Users\alice\AppData\Local\MetroDeck\uninstall.exe"));
        assert!(ps.contains(r"[IO.Directory]::Delete('C:\Users\alice\AppData\Local\MetroDeck', $false)"));

        // Invalid /D= fails hard (never silently falls back to default_install_dir)
        assert!(parse_custom_dir(&["setup.exe".into(), r"/D=C:\Windows".into()], false).is_err());
        assert!(parse_custom_dir(&["setup.exe".into(), "/D=".into()], false).is_err());
        assert!(parse_custom_dir(&["setup.exe".into(), r"/D=C:\Users\alice\Documents".into()], true).is_err());
        assert_eq!(
            parse_custom_dir(&["setup.exe".into(), r"/D=D:\a\_temp\MetroDeck".into()], true).unwrap(),
            Some(PathBuf::from(r"D:\a\_temp\MetroDeck"))
        );
        assert_eq!(parse_custom_dir(&["setup.exe".into(), "/S".into()], false).unwrap(), None);

        // Uninstall registry commands persist /D="<install_dir>"
        let (u_cmd, q_cmd) = format_uninstall_registry_commands(
            Path::new(r"D:\Apps\MetroDeck"),
            Path::new(r"D:\Apps\MetroDeck\uninstall.exe"),
        );
        assert_eq!(
            u_cmd,
            r#""D:\Apps\MetroDeck\uninstall.exe" --uninstall /D="D:\Apps\MetroDeck""#
        );
        assert_eq!(
            q_cmd,
            r#""D:\Apps\MetroDeck\uninstall.exe" --uninstall /S /D="D:\Apps\MetroDeck""#
        );

        assert_eq!(
            parse_cli_flags(&["setup.exe".into(), "--silent".into(), "--launch".into()]),
            (true, false, true)
        );
        assert_eq!(
            parse_cli_flags(&["setup.exe".into(), "/S".into(), "/L".into()]),
            (true, false, true)
        );
        assert_eq!(
            parse_cli_flags(&["setup.exe".into(), "/S".into(), "/U".into()]),
            (true, true, false)
        );
    }
}
