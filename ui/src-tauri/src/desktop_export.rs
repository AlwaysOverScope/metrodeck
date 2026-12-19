//! Native OS "Save As" export dialog and "Show in Folder" helper for macOS, Windows, and Linux.
//!
//! Security & UX invariants:
//! - Filenames are strictly sanitized (path separators, `..`, and control chars stripped) before
//!   passing to OS dialogs or constructing fallback paths.
//! - User-controlled strings are NEVER interpolated into AppleScript/PowerShell/shell source code;
//!   they are passed exclusively via argv or environment variables.
//! - Payloads are size-capped (64 MiB decoded) to prevent accidental memory exhaustion.

use serde::Serialize;

#[cfg(not(mobile))]
use base64::Engine;
#[cfg(not(mobile))]
use std::path::{Path, PathBuf};
#[cfg(not(mobile))]
use std::process::{Command, Output, Stdio};
#[cfg(not(mobile))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(mobile))]
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(not(mobile))]
const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;

#[cfg(not(mobile))]
struct ActiveExportDialog {
    token: u64,
    pid: u32,
    cancelled: Arc<AtomicBool>,
}

#[cfg(not(mobile))]
static ACTIVE_EXPORT_DIALOG: OnceLock<Mutex<Option<ActiveExportDialog>>> = OnceLock::new();
#[cfg(not(mobile))]
static EXPORT_DIALOG_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(not(mobile))]
fn active_dialog_slot() -> &'static Mutex<Option<ActiveExportDialog>> {
    ACTIVE_EXPORT_DIALOG.get_or_init(|| Mutex::new(None))
}

#[cfg(target_os = "windows")]
mod win32_dialog {
    const PROCESS_TERMINATE: u32 = 0x0001;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
        fn TerminateProcess(h_process: isize, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(h_wnd: isize) -> i32;
        fn IsIconic(h_wnd: isize) -> i32;
        fn IsWindowVisible(h_wnd: isize) -> i32;
        fn GetLastActivePopup(h_wnd: isize) -> isize;
        fn ShowWindow(h_wnd: isize, n_cmd_show: i32) -> i32;
        fn SetForegroundWindow(h_wnd: isize) -> i32;
        fn BringWindowToTop(h_wnd: isize) -> i32;
        fn GetWindowThreadProcessId(h_wnd: isize, lpdw_process_id: *mut u32) -> u32;
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(isize, isize) -> i32,
            l_param: isize,
        ) -> i32;
    }

    pub fn terminate_pid(pid: u32) {
        if pid == 0 {
            return;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle != 0 {
                let _ = TerminateProcess(handle, 1);
                let _ = CloseHandle(handle);
            }
        }
    }

    fn surface_hwnd(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            if IsWindow(hwnd) == 0 {
                return;
            }
            if IsIconic(hwnd) != 0 {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else if IsWindowVisible(hwnd) == 0 {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    struct EnumPidCtx {
        target_pid: u32,
        found_hwnd: isize,
    }

    unsafe extern "system" fn enum_windows_for_pid(hwnd: isize, l_param: isize) -> i32 {
        let ctx = &mut *(l_param as *mut EnumPidCtx);
        let mut proc_id: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, &mut proc_id);
        if proc_id == ctx.target_pid && (IsWindowVisible(hwnd) != 0 || IsIconic(hwnd) != 0) {
            ctx.found_hwnd = hwnd;
            return 0; // stop enumeration
        }
        1
    }

    pub fn focus_dialog(owner_hwnd: isize, dialog_pid: u32) -> bool {
        unsafe {
            if owner_hwnd != 0 && IsWindow(owner_hwnd) != 0 {
                let popup = GetLastActivePopup(owner_hwnd);
                if popup != 0 && popup != owner_hwnd && IsWindow(popup) != 0 {
                    surface_hwnd(popup);
                    return true;
                }
            }
            if dialog_pid != 0 {
                let mut ctx = EnumPidCtx {
                    target_pid: dialog_pid,
                    found_hwnd: 0,
                };
                let _ = EnumWindows(
                    enum_windows_for_pid,
                    (&mut ctx as *mut EnumPidCtx) as isize,
                );
                if ctx.found_hwnd != 0 {
                    surface_hwnd(ctx.found_hwnd);
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(all(unix, not(target_os = "android")))]
fn terminate_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    let _ = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "windows")]
fn terminate_pid(pid: u32) {
    win32_dialog::terminate_pid(pid);
}

/// Immediately cancels and terminates any active native Save As dialog child process.
/// Called when the MetroDeck window closes, when the app exits, or before opening a new dialog
/// so an orphaned/minimized dialog can never leave Export stuck.
#[cfg(not(mobile))]
pub fn cancel_active_export_dialog() {
    let active = active_dialog_slot()
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    if let Some(entry) = active {
        entry.cancelled.store(true, Ordering::SeqCst);
        terminate_pid(entry.pid);
    }
}

#[cfg(not(mobile))]
fn active_export_dialog_pid() -> Option<u32> {
    active_dialog_slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|e| e.pid))
}

/// Restores and brings an active Save As dialog to the foreground when the user focuses or clicks
/// MetroDeck (e.g. after minimizing the dialog or switching windows).
#[cfg(not(mobile))]
pub fn focus_active_export_dialog_for_hwnd(owner_hwnd: isize) -> bool {
    let Some(pid) = active_export_dialog_pid() else {
        return false;
    };
    #[cfg(target_os = "windows")]
    {
        win32_dialog::focus_dialog(owner_hwnd, pid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (owner_hwnd, pid);
        false
    }
}

#[cfg(desktop)]
pub fn focus_active_export_dialog_window(window: &tauri::Window) {
    #[cfg(target_os = "windows")]
    let owner_hwnd = window.hwnd().ok().map(|h| h.0 as isize).unwrap_or(0);
    #[cfg(not(target_os = "windows"))]
    let owner_hwnd = {
        let _ = window;
        0isize
    };
    let _ = focus_active_export_dialog_for_hwnd(owner_hwnd);
}

#[cfg(not(mobile))]
fn run_tracked_dialog_command(cmd: &mut Command) -> Result<Option<Output>, std::io::Error> {
    // Clean up any stale dialog left over from an interrupted attempt before opening a new one.
    cancel_active_export_dialog();

    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let token = EXPORT_DIALOG_SEQ.fetch_add(1, Ordering::Relaxed);
    let cancelled = Arc::new(AtomicBool::new(false));

    if let Ok(mut guard) = active_dialog_slot().lock() {
        *guard = Some(ActiveExportDialog {
            token,
            pid,
            cancelled: Arc::clone(&cancelled),
        });
    }

    let output_res = child.wait_with_output();

    if let Ok(mut guard) = active_dialog_slot().lock() {
        if guard.as_ref().map(|e| e.token) == Some(token) {
            *guard = None;
        }
    }

    if cancelled.load(Ordering::SeqCst) {
        return Ok(None);
    }

    output_res.map(Some)
}

#[derive(Debug, Clone, Serialize)]
pub struct SaveExportedFileResult {
    pub saved: bool,
    pub cancelled: bool,
    pub path: Option<String>,
    pub filename: String,
    pub byte_length: usize,
}

#[cfg(not(mobile))]
pub(crate) fn filter_spec_for_mime(mime_type: &str, filename: &str) -> (&'static str, &'static str) {
    let mime = mime_type.trim().to_ascii_lowercase();
    let lower = filename.trim().to_ascii_lowercase();
    if mime == "application/pdf" || lower.ends_with(".pdf") {
        ("PDF Document", "pdf")
    } else if mime == "image/png" || lower.ends_with(".png") {
        ("PNG Image", "png")
    } else if mime == "image/svg+xml" || lower.ends_with(".svg") {
        ("SVG Image", "svg")
    } else if mime == "text/markdown" || lower.ends_with(".md") {
        ("Markdown Document", "md")
    } else {
        ("File", "")
    }
}

#[cfg(not(mobile))]
pub(crate) fn sanitize_export_filename(raw: &str, fallback_ext: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect();

    let mut collapsed = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    while collapsed.contains("..") {
        collapsed = collapsed.replace("..", "-");
    }
    let trimmed = collapsed.trim_matches(|c| c == '.' || c == ' ' || c == '-');

    let fallback_base = if fallback_ext.is_empty() {
        "diagram-export".to_string()
    } else {
        format!("diagram-note.{fallback_ext}")
    };

    if trimmed.is_empty() {
        return fallback_base;
    }

    let bounded: String = trimmed.chars().take(180).collect();
    if fallback_ext.is_empty() {
        bounded
    } else {
        let suffix = format!(".{fallback_ext}");
        if bounded.to_ascii_lowercase().ends_with(&suffix) {
            bounded
        } else {
            format!("{bounded}{suffix}")
        }
    }
}

#[cfg(not(mobile))]
pub(crate) fn ensure_extension(path: PathBuf, ext: &str) -> PathBuf {
    if ext.is_empty() || path.extension().is_some() {
        return path;
    }
    let mut os = path.into_os_string();
    os.push(".");
    os.push(ext);
    PathBuf::from(os)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn resolve_downloads_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DOWNLOAD_DIR") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let dl = PathBuf::from(&home).join("Downloads");
        if dl.is_dir() {
            return dl;
        }
        return PathBuf::from(home);
    }
    std::env::temp_dir()
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn unique_path_in_dir(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("diagram-note");
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    for idx in 1..=999 {
        let name = if ext.is_empty() {
            format!("{stem}-{idx}")
        } else {
            format!("{stem}-{idx}.{ext}")
        };
        let next = dir.join(name);
        if !next.exists() {
            return next;
        }
    }
    candidate
}

#[cfg(target_os = "macos")]
fn pick_save_path(
    title: &str,
    filename: &str,
    _filter_label: &str,
    _ext: &str,
    _owner_hwnd: isize,
) -> Result<Option<PathBuf>, String> {
    let mut cmd = Command::new("osascript");
    cmd.args([
        "-e",
        "on run argv",
        "-e",
        "set promptText to item 1 of argv",
        "-e",
        "set defaultName to item 2 of argv",
        "-e",
        "tell current application to activate",
        "-e",
        "set chosenFile to choose file name with prompt promptText default name defaultName default location (path to downloads folder)",
        "-e",
        "return POSIX path of chosenFile",
        "-e",
        "end run",
        "--",
        title,
        filename,
    ]);
    let Some(output) = run_tracked_dialog_command(&mut cmd)
        .map_err(|err| format!("Failed to open macOS Save As dialog: {err}"))?
    else {
        return Ok(None);
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("-128") || stderr.to_ascii_lowercase().contains("cancel") {
            return Ok(None);
        }
        return Err(format!("Save As dialog failed: {}", stderr.trim()));
    }

    let chosen = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if chosen.is_empty() {
        Ok(None)
    } else {
        Ok(Some(PathBuf::from(chosen)))
    }
}

#[cfg(target_os = "windows")]
fn pick_save_path(
    title: &str,
    filename: &str,
    filter_label: &str,
    ext: &str,
    owner_hwnd: isize,
) -> Result<Option<PathBuf>, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let filter = if ext.is_empty() {
        "All Files (*.*)|*.*".to_string()
    } else {
        format!("{filter_label} (*.{ext})|*.{ext}|All Files (*.*)|*.*")
    };

    const PS_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
$owner = $null
[long]$ownerHwnd = 0
if ([long]::TryParse($env:METRODECK_EXPORT_OWNER_HWND, [ref]$ownerHwnd) -and $ownerHwnd -ne 0) {
  try {
    Add-Type -ReferencedAssemblies 'System.Windows.Forms' -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Windows.Forms;
public sealed class MetroDeckOwnerWindow : IWin32Window {
  private readonly IntPtr _hwnd;
  public MetroDeckOwnerWindow(long hwnd) { _hwnd = new IntPtr(hwnd); }
  public IntPtr Handle { get { return _hwnd; } }
  [DllImport("user32.dll")]
  public static extern bool IsWindow(IntPtr hWnd);
}
"@
    if ([MetroDeckOwnerWindow]::IsWindow([IntPtr]$ownerHwnd)) {
      $owner = New-Object MetroDeckOwnerWindow($ownerHwnd)
    }
  } catch {
    $owner = $null
  }
}
$dlg = New-Object System.Windows.Forms.SaveFileDialog
$dlg.Title = $env:METRODECK_EXPORT_TITLE
$dlg.FileName = $env:METRODECK_EXPORT_FILENAME
$dlg.Filter = $env:METRODECK_EXPORT_FILTER
$dlg.OverwritePrompt = $true
$dlg.AddExtension = $true
$dlg.AutoUpgradeEnabled = $true
$downloads = Join-Path $env:USERPROFILE 'Downloads'
if (Test-Path $downloads) { $dlg.InitialDirectory = $downloads }
if ($null -ne $owner) {
  $res = $dlg.ShowDialog($owner)
} else {
  $res = $dlg.ShowDialog()
}
if ($res -eq [System.Windows.Forms.DialogResult]::OK) {
  [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
  Write-Output $dlg.FileName
}
"#;

    let mut cmd = Command::new("powershell.exe");
    cmd.creation_flags(CREATE_NO_WINDOW)
        .args([
            "-STA",
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            PS_SCRIPT,
        ])
        .env("METRODECK_EXPORT_TITLE", title)
        .env("METRODECK_EXPORT_FILENAME", filename)
        .env("METRODECK_EXPORT_FILTER", filter)
        .env("METRODECK_EXPORT_OWNER_HWND", owner_hwnd.to_string());

    let Some(output) = run_tracked_dialog_command(&mut cmd)
        .map_err(|err| format!("Failed to open Windows Save As dialog: {err}"))?
    else {
        return Ok(None);
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Save As dialog failed: {}", stderr.trim()));
    }

    let chosen = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if chosen.is_empty() {
        Ok(None)
    } else {
        Ok(Some(PathBuf::from(chosen)))
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn pick_save_path(
    title: &str,
    filename: &str,
    filter_label: &str,
    ext: &str,
    _owner_hwnd: isize,
) -> Result<Option<PathBuf>, String> {
    let downloads = resolve_downloads_dir();
    let initial = downloads.join(filename);
    let initial_str = initial.to_string_lossy().to_string();

    let mut zenity = Command::new("zenity");
    zenity.args([
        "--file-selection",
        "--save",
        "--confirm-overwrite",
        "--modal",
        "--title",
        title,
        "--filename",
        &initial_str,
    ]);
    if !ext.is_empty() {
        zenity.args([
            "--file-filter",
            &format!("{filter_label} (*.{ext}) | *.{ext}"),
            "--file-filter",
            "All files | *",
        ]);
    }
    match run_tracked_dialog_command(&mut zenity) {
        Ok(None) => return Ok(None),
        Ok(Some(out)) => {
            if out.status.success() {
                let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok(if chosen.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(chosen))
                });
            }
            if out.status.code() == Some(1) {
                return Ok(None);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Failed to launch zenity Save As dialog: {err}")),
    }

    let kdialog_filter = if ext.is_empty() {
        "*|All Files".to_string()
    } else {
        format!("*.{ext}|{filter_label}")
    };
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--title", title, "--getsavefilename", &initial_str, &kdialog_filter]);
    match run_tracked_dialog_command(&mut kdialog) {
        Ok(None) => return Ok(None),
        Ok(Some(out)) => {
            if out.status.success() {
                let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok(if chosen.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(chosen))
                });
            }
            if out.status.code() == Some(1) {
                return Ok(None);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Failed to launch kdialog Save As dialog: {err}")),
    }

    // Fallback for minimal Linux desktops without zenity/kdialog: save directly to Downloads
    Ok(Some(unique_path_in_dir(&downloads, filename)))
}

#[tauri::command]
pub fn focus_active_export_dialog(window: tauri::WebviewWindow) -> bool {
    #[cfg(mobile)]
    {
        let _ = window;
        false
    }
    #[cfg(not(mobile))]
    {
        #[cfg(target_os = "windows")]
        let owner_hwnd = window.hwnd().ok().map(|h| h.0 as isize).unwrap_or(0);
        #[cfg(not(target_os = "windows"))]
        let owner_hwnd = {
            let _ = window;
            0isize
        };
        focus_active_export_dialog_for_hwnd(owner_hwnd)
    }
}

#[tauri::command]
pub async fn save_exported_file(
    window: tauri::WebviewWindow,
    default_filename: String,
    mime_type: String,
    content_base64: String,
) -> Result<SaveExportedFileResult, String> {
    #[cfg(mobile)]
    {
        let _ = (window, default_filename, mime_type, content_base64);
        return Err("Native Save As dialog is only supported on Desktop".to_string());
    }

    #[cfg(not(mobile))]
    {
        let (filter_label, ext) = filter_spec_for_mime(&mime_type, &default_filename);
        let safe_filename = sanitize_export_filename(&default_filename, ext);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(content_base64.trim())
            .map_err(|err| format!("Invalid export payload encoding: {err}"))?;
        if bytes.is_empty() {
            return Err("Export payload is empty".to_string());
        }
        if bytes.len() > MAX_EXPORT_BYTES {
            return Err(format!(
                "Export payload exceeds maximum supported size ({} bytes)",
                MAX_EXPORT_BYTES
            ));
        }

        // Ensure the parent MetroDeck window is visible & unminimized before attaching Save As.
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();

        #[cfg(target_os = "windows")]
        let owner_hwnd = window.hwnd().ok().map(|h| h.0 as isize).unwrap_or(0);
        #[cfg(not(target_os = "windows"))]
        let owner_hwnd = 0isize;

        let dialog_title = format!("Save {filter_label}");
        let byte_length = bytes.len();

        tokio::task::spawn_blocking(move || {
            let chosen = pick_save_path(&dialog_title, &safe_filename, filter_label, ext, owner_hwnd)?;
            let Some(raw_path) = chosen else {
                return Ok(SaveExportedFileResult {
                    saved: false,
                    cancelled: true,
                    path: None,
                    filename: safe_filename,
                    byte_length: 0,
                });
            };

            let final_path = ensure_extension(raw_path, ext);
            if let Some(parent) = final_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| format!("Failed to create destination folder: {err}"))?;
                }
            }
            std::fs::write(&final_path, &bytes)
                .map_err(|err| format!("Failed to write exported file: {err}"))?;

            let saved_name = final_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&safe_filename)
                .to_string();

            Ok(SaveExportedFileResult {
                saved: true,
                cancelled: false,
                path: Some(final_path.to_string_lossy().to_string()),
                filename: saved_name,
                byte_length,
            })
        })
        .await
        .map_err(|err| format!("Save As task panicked: {err}"))?
    }
}

#[tauri::command]
pub async fn reveal_exported_file(path: String) -> Result<bool, String> {
    #[cfg(mobile)]
    {
        let _ = path;
        return Ok(false);
    }

    #[cfg(not(mobile))]
    {
        let trimmed = path.trim().to_string();
        if trimmed.is_empty() {
            return Err("Exported file path is empty".to_string());
        }
        tokio::task::spawn_blocking(move || {
            let file_path = PathBuf::from(&trimmed);
            if !file_path.is_file() {
                return Err("Exported file no longer exists on disk".to_string());
            }
            reveal_path_in_os_file_manager(&file_path)
        })
        .await
        .map_err(|err| format!("Reveal file task failed: {err}"))?
    }
}

#[cfg(target_os = "macos")]
fn reveal_path_in_os_file_manager(path: &Path) -> Result<bool, String> {
    std::process::Command::new("open")
        .arg("-R")
        .arg("--")
        .arg(path)
        .status()
        .map(|s| s.success())
        .map_err(|err| format!("Failed to reveal file in Finder: {err}"))
}

#[cfg(target_os = "windows")]
fn reveal_path_in_os_file_manager(path: &Path) -> Result<bool, String> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let cleaned = canonical
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    std::process::Command::new("explorer.exe")
        .arg(format!("/select,{cleaned}"))
        .status()
        .map(|_| true)
        .map_err(|err| format!("Failed to reveal file in Explorer: {err}"))
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn reveal_path_in_os_file_manager(path: &Path) -> Result<bool, String> {
    let dir = path.parent().unwrap_or(path);
    std::process::Command::new("xdg-open")
        .arg(dir)
        .status()
        .map(|s| s.success())
        .map_err(|err| format!("Failed to open containing folder: {err}"))
}

#[cfg(all(test, not(mobile)))]
mod tests {
    use super::{
        active_export_dialog_pid, cancel_active_export_dialog, ensure_extension,
        filter_spec_for_mime, run_tracked_dialog_command, sanitize_export_filename,
    };
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    #[test]
    fn cancel_active_export_dialog_terminates_blocked_child_cleanly() {
        let handle = std::thread::spawn(|| {
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            run_tracked_dialog_command(&mut cmd)
        });

        let wait_start = Instant::now();
        while active_export_dialog_pid().is_none() && wait_start.elapsed() < Duration::from_secs(3)
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            active_export_dialog_pid().is_some(),
            "expected tracked export dialog child PID to be registered"
        );

        let cancel_start = Instant::now();
        cancel_active_export_dialog();
        let res = handle
            .join()
            .expect("tracked dialog thread should join cleanly")
            .expect("cancelled dialog should not return an I/O error");
        assert!(
            res.is_none(),
            "cancelled dialog must return Ok(None) so export resolves as cancelled"
        );
        assert!(
            cancel_start.elapsed() < Duration::from_secs(3),
            "cancellation must unblock promptly instead of hanging"
        );
        assert!(
            active_export_dialog_pid().is_none(),
            "active dialog slot must be cleared after cancellation"
        );
    }

    #[test]
    fn sanitize_export_filename_strips_traversal_and_enforces_extension() {
        assert_eq!(
            sanitize_export_filename("../../etc/passwd", "pdf"),
            "etc-passwd.pdf"
        );
        assert_eq!(
            sanitize_export_filename("Arch: v2 / prod?.png", "png"),
            "Arch- v2 - prod-.png"
        );
        assert_eq!(
            sanitize_export_filename("   ...  ", "pdf"),
            "diagram-note.pdf"
        );
        assert_eq!(
            sanitize_export_filename("ArchitectureDiagram.PDF", "pdf"),
            "ArchitectureDiagram.PDF"
        );
    }

    #[test]
    fn filter_spec_and_ensure_extension_behave_consistently() {
        assert_eq!(filter_spec_for_mime("application/pdf", "a.bin"), ("PDF Document", "pdf"));
        assert_eq!(filter_spec_for_mime("image/png", "a.bin"), ("PNG Image", "png"));
        assert_eq!(filter_spec_for_mime("application/octet-stream", "chart.png"), ("PNG Image", "png"));

        assert_eq!(
            ensure_extension(PathBuf::from("/tmp/Architecture"), "pdf"),
            PathBuf::from("/tmp/Architecture.pdf")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("/tmp/Architecture.pdf"), "pdf"),
            PathBuf::from("/tmp/Architecture.pdf")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("/tmp/Custom.custom"), "pdf"),
            PathBuf::from("/tmp/Custom.custom")
        );
    }
}
