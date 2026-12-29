//! Native OS "Save As" export dialog and "Show in Folder" helper for macOS, Windows, and Linux.
//!
//! Security & UX invariants:
//! - Filenames are strictly sanitized (path separators, commas, `..`, and control chars stripped)
//!   before passing to OS dialogs or constructing fallback paths.
//! - MIME types and extensions are strictly allowlisted so exports can never write executable
//!   formats (`.sh`, `.desktop`, `.AppImage`, `.exe`, etc.).
//! - User-controlled strings are NEVER interpolated into AppleScript/PowerShell/shell source code;
//!   they are passed exclusively via argv or environment variables.
//! - Payloads are size-capped BEFORE base64 decoding (64 MiB decoded) to prevent memory exhaustion.
//! - Exported files are written atomically via `OpenOptions::create_new` without following symlinks.
//! - `reveal_exported_file` only reveals canonical paths recorded by `save_exported_file` in this
//!   session (closing arbitrary file-existence oracles, UNC SMB leaks, and arbitrary path opening).

use serde::Serialize;

#[cfg(not(mobile))]
use base64::Engine;
#[cfg(not(mobile))]
use std::collections::VecDeque;
#[cfg(not(mobile))]
use std::fs::{self, OpenOptions};
#[cfg(not(mobile))]
use std::io::{Read, Write};
#[cfg(not(mobile))]
use std::path::{Path, PathBuf};
#[cfg(not(mobile))]
use std::process::{Child, Command, Output, Stdio};
#[cfg(not(mobile))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(mobile))]
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(not(mobile))]
const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;
#[cfg(not(mobile))]
const MAX_EXPORT_BASE64_BYTES: usize = MAX_EXPORT_BYTES * 4 / 3 + 4;
#[cfg(not(mobile))]
const MAX_RECENT_EXPORTS: usize = 128;

#[cfg(not(mobile))]
struct ActiveExportDialog {
    token: u64,
    pid: u32,
    child: Arc<Mutex<Option<Child>>>,
    cancelled: Arc<AtomicBool>,
}

#[cfg(not(mobile))]
static ACTIVE_EXPORT_DIALOG: OnceLock<Mutex<Option<ActiveExportDialog>>> = OnceLock::new();
#[cfg(not(mobile))]
static EXPORT_DIALOG_SEQ: AtomicU64 = AtomicU64::new(1);
#[cfg(not(mobile))]
static RECENT_EXPORTED_FILES: OnceLock<Mutex<VecDeque<PathBuf>>> = OnceLock::new();

#[cfg(not(mobile))]
fn active_dialog_slot() -> &'static Mutex<Option<ActiveExportDialog>> {
    ACTIVE_EXPORT_DIALOG.get_or_init(|| Mutex::new(None))
}

#[cfg(not(mobile))]
fn recent_exports_slot() -> &'static Mutex<VecDeque<PathBuf>> {
    RECENT_EXPORTED_FILES.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_RECENT_EXPORTS)))
}

#[cfg(not(mobile))]
fn record_exported_file(path: &Path) {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(mut guard) = recent_exports_slot().lock() {
        if let Some(pos) = guard.iter().position(|p| p == &canonical) {
            guard.remove(pos);
        }
        while guard.len() >= MAX_RECENT_EXPORTS {
            guard.pop_front();
        }
        guard.push_back(canonical);
    }
}

#[cfg(not(mobile))]
fn is_recently_exported_file(path: &Path) -> bool {
    recent_exports_slot()
        .lock()
        .ok()
        .map(|guard| guard.iter().any(|p| p == path))
        .unwrap_or(false)
}

#[cfg(not(mobile))]
pub(crate) fn is_unc_path(raw: &str) -> bool {
    raw.starts_with(r"\\") || raw.starts_with("//")
}

#[cfg(not(mobile))]
fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        return (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn resolve_linux_bin(candidates: &[&str], fallback: &str) -> PathBuf {
    for candidate in candidates {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from(fallback)
}

#[cfg(target_os = "windows")]
fn windows_system_root() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

#[cfg(target_os = "windows")]
mod win32_dialog {
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;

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

/// Immediately cancels and terminates any active native Save As dialog child process.
/// Terminates the live unreaped `Child` handle directly rather than signalling a bare PID,
/// eliminating PID-reuse races.
#[cfg(not(mobile))]
pub fn cancel_active_export_dialog() {
    let active = active_dialog_slot()
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    if let Some(entry) = active {
        entry.cancelled.store(true, Ordering::SeqCst);
        if let Ok(mut child_guard) = entry.child.lock() {
            if let Some(ref mut child) = *child_guard {
                let _ = child.kill();
            }
        }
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

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let child_arc = Arc::new(Mutex::new(Some(child)));
    let token = EXPORT_DIALOG_SEQ.fetch_add(1, Ordering::Relaxed);
    let cancelled = Arc::new(AtomicBool::new(false));

    if let Ok(mut guard) = active_dialog_slot().lock() {
        *guard = Some(ActiveExportDialog {
            token,
            pid,
            child: Arc::clone(&child_arc),
            cancelled: Arc::clone(&cancelled),
        });
    }

    // Read stdout/stderr pipes to EOF without holding the `Child` lock so cancellation can
    // call `child.kill()` on the live unreaped child handle.
    let stderr_reader = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            pipe.read_to_end(&mut buf)?;
        }
        Ok(buf)
    });

    let mut stdout_buf = Vec::new();
    let stdout_res = if let Some(mut pipe) = stdout_pipe {
        pipe.read_to_end(&mut stdout_buf)
    } else {
        Ok(0)
    };
    let stderr_res = stderr_reader
        .join()
        .unwrap_or_else(|_| Ok(Vec::new()));

    // Clear the global active slot BEFORE reaping the child so no concurrent canceller can
    // ever observe the slot after `child.wait()` releases the OS PID.
    if let Ok(mut guard) = active_dialog_slot().lock() {
        if guard.as_ref().map(|e| e.token) == Some(token) {
            *guard = None;
        }
    }

    let child_opt = child_arc
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let status = match child_opt {
        Some(mut c) => c.wait()?,
        None => {
            return Ok(None);
        }
    };

    if cancelled.load(Ordering::SeqCst) {
        return Ok(None);
    }

    stdout_res?;
    let stderr_buf = stderr_res?;

    Ok(Some(Output {
        status,
        stdout: stdout_buf,
        stderr: stderr_buf,
    }))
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
pub(crate) fn filter_spec_for_mime(
    mime_type: &str,
    filename: &str,
) -> Result<(&'static str, &'static str), String> {
    let mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let lower = filename.trim().to_ascii_lowercase();
    let generic_mime = mime.is_empty() || mime == "application/octet-stream";

    if mime == "application/pdf" || (generic_mime && lower.ends_with(".pdf")) {
        Ok(("PDF Document", "pdf"))
    } else if mime == "image/png" || (generic_mime && lower.ends_with(".png")) {
        Ok(("PNG Image", "png"))
    } else if mime == "image/svg+xml" || (generic_mime && lower.ends_with(".svg")) {
        Ok(("SVG Image", "svg"))
    } else if mime == "text/markdown" || (generic_mime && lower.ends_with(".md")) {
        Ok(("Markdown Document", "md"))
    } else if mime == "text/plain" || (generic_mime && lower.ends_with(".txt")) {
        Ok(("Text Document", "txt"))
    } else if mime == "application/json" || (generic_mime && lower.ends_with(".json")) {
        Ok(("JSON Document", "json"))
    } else if mime
        == "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        || (generic_mime && lower.ends_with(".pptx"))
    {
        Ok(("PowerPoint Presentation", "pptx"))
    } else if mime == "text/html" || (generic_mime && lower.ends_with(".html")) {
        Ok(("HTML Document", "html"))
    } else {
        Err(format!(
            "Unsupported export file type (mime='{mime_type}', filename='{filename}')"
        ))
    }
}

#[cfg(not(mobile))]
pub(crate) fn sanitize_export_filename(raw: &str, fallback_ext: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ',' => '-',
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

#[cfg(not(mobile))]
fn random_export_nonce() -> Result<String, String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut raw = [0u8; 12];
    getrandom::getrandom(&mut raw)
        .map_err(|e| format!("Failed generating export staging nonce: {e}"))?;
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in &raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// Atomically writes `bytes` to `final_path` via a sibling `O_CREAT | O_EXCL` temporary file
/// without following symlinks or Windows reparse points.
#[cfg(not(mobile))]
fn write_export_file_atomic(final_path: &Path, bytes: &[u8]) -> Result<(), String> {
    if is_reparse_or_symlink(final_path) {
        return Err("Refusing to write exported file over a symbolic link".to_string());
    }
    let parent = final_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Invalid destination folder for exported file".to_string())?;
    if !parent.exists() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create destination folder: {err}"))?;
    }
    if is_reparse_or_symlink(parent) {
        return Err("Refusing to write exported file inside a symbolic link directory".to_string());
    }

    let nonce = random_export_nonce()?;
    let tmp_path = parent.join(format!(".metrodeck-export-{nonce}.tmp"));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|err| format!("Failed to create temporary export file: {err}"))?;
    if let Err(err) = file.write_all(bytes).and_then(|_| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write exported file: {err}"));
    }
    drop(file);

    if is_reparse_or_symlink(final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err("Refusing to write exported file over a symbolic link".to_string());
    }
    #[cfg(target_os = "windows")]
    if final_path.exists() {
        let _ = fs::remove_file(final_path);
    }
    if let Err(err) = fs::rename(&tmp_path, final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to finalize exported file: {err}"));
    }
    Ok(())
}

/// Atomically creates a unique non-existing file inside `dir` using `O_CREAT | O_EXCL`
/// (`create_new(true)`), which rejects both regular collisions and dangling symlinks.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn write_unique_export_file_in_dir(
    dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;

    if !dir.is_dir() {
        return Err(format!(
            "Export destination directory does not exist: {}",
            dir.display()
        ));
    }
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("diagram-note");
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");

    for idx in 0..=999 {
        let candidate_name = if idx == 0 {
            filename.to_string()
        } else if ext.is_empty() {
            format!("{stem}-{idx}")
        } else {
            format!("{stem}-{idx}.{ext}")
        };
        let candidate = dir.join(candidate_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(err) = file.write_all(bytes).and_then(|_| file.flush()) {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(format!("Failed to write exported file: {err}"));
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!("Failed to create exported file: {err}"));
            }
        }
    }

    Err(format!(
        "Too many conflicting export files for '{filename}' in {}",
        dir.display()
    ))
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn resolve_downloads_dir_strict() -> Result<PathBuf, String> {
    if let Ok(xdg) = std::env::var("XDG_DOWNLOAD_DIR") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                return Ok(p);
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let dl = PathBuf::from(&home).join("Downloads");
        if dl.is_dir() {
            return Ok(dl);
        }
    }
    Err(
        "No Save As dialog (zenity or kdialog) is installed and ~/Downloads does not exist; refusing to write into $HOME"
            .to_string(),
    )
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
enum LinuxSaveChoice {
    Chosen(PathBuf),
    FallbackDownloads(PathBuf),
    Cancelled,
}

#[cfg(target_os = "macos")]
fn pick_save_path(
    title: &str,
    filename: &str,
    _filter_label: &str,
    _ext: &str,
    _owner_hwnd: isize,
) -> Result<Option<PathBuf>, String> {
    let mut cmd = Command::new("/usr/bin/osascript");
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

    let ps = windows_system_root()
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let mut cmd = Command::new(ps);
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
fn pick_save_path_linux(
    title: &str,
    filename: &str,
    filter_label: &str,
    ext: &str,
) -> Result<LinuxSaveChoice, String> {
    let initial_dir = resolve_downloads_dir_strict().ok().or_else(|| {
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
    });
    let initial = initial_dir
        .map(|d| d.join(filename))
        .unwrap_or_else(|| PathBuf::from(filename));
    let initial_str = initial.to_string_lossy().to_string();

    let zenity_bin = resolve_linux_bin(&["/usr/bin/zenity", "/bin/zenity"], "zenity");
    let mut zenity = Command::new(zenity_bin);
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
        Ok(None) => return Ok(LinuxSaveChoice::Cancelled),
        Ok(Some(out)) => {
            if out.status.success() {
                let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok(if chosen.is_empty() {
                    LinuxSaveChoice::Cancelled
                } else {
                    LinuxSaveChoice::Chosen(PathBuf::from(chosen))
                });
            }
            if out.status.code() == Some(1) {
                return Ok(LinuxSaveChoice::Cancelled);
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
    let kdialog_bin = resolve_linux_bin(&["/usr/bin/kdialog", "/bin/kdialog"], "kdialog");
    let mut kdialog = Command::new(kdialog_bin);
    kdialog.args(["--title", title, "--getsavefilename", &initial_str, &kdialog_filter]);
    match run_tracked_dialog_command(&mut kdialog) {
        Ok(None) => return Ok(LinuxSaveChoice::Cancelled),
        Ok(Some(out)) => {
            if out.status.success() {
                let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok(if chosen.is_empty() {
                    LinuxSaveChoice::Cancelled
                } else {
                    LinuxSaveChoice::Chosen(PathBuf::from(chosen))
                });
            }
            if out.status.code() == Some(1) {
                return Ok(LinuxSaveChoice::Cancelled);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Failed to launch kdialog Save As dialog: {err}")),
    }

    // Fallback for minimal Linux desktops without zenity/kdialog: require an existing Downloads dir
    // and never silently write into $HOME.
    let downloads = resolve_downloads_dir_strict()?;
    Ok(LinuxSaveChoice::FallbackDownloads(downloads))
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
        let (filter_label, ext) = filter_spec_for_mime(&mime_type, &default_filename)?;
        let safe_filename = sanitize_export_filename(&default_filename, ext);
        let trimmed_b64 = content_base64.trim();
        if trimmed_b64.len() > MAX_EXPORT_BASE64_BYTES {
            return Err(format!(
                "Export payload exceeds maximum supported size ({} bytes)",
                MAX_EXPORT_BYTES
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(trimmed_b64)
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
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
            let final_path = {
                let _ = owner_hwnd;
                match pick_save_path_linux(&dialog_title, &safe_filename, filter_label, ext)? {
                    LinuxSaveChoice::Cancelled => {
                        return Ok(SaveExportedFileResult {
                            saved: false,
                            cancelled: true,
                            path: None,
                            filename: safe_filename,
                            byte_length: 0,
                        });
                    }
                    LinuxSaveChoice::FallbackDownloads(downloads_dir) => {
                        write_unique_export_file_in_dir(&downloads_dir, &safe_filename, &bytes)?
                    }
                    LinuxSaveChoice::Chosen(raw_path) => {
                        let dest = ensure_extension(raw_path, ext);
                        write_export_file_atomic(&dest, &bytes)?;
                        dest
                    }
                }
            };

            #[cfg(any(target_os = "macos", target_os = "windows"))]
            let final_path = {
                let chosen =
                    pick_save_path(&dialog_title, &safe_filename, filter_label, ext, owner_hwnd)?;
                let Some(raw_path) = chosen else {
                    return Ok(SaveExportedFileResult {
                        saved: false,
                        cancelled: true,
                        path: None,
                        filename: safe_filename,
                        byte_length: 0,
                    });
                };
                let dest = ensure_extension(raw_path, ext);
                write_export_file_atomic(&dest, &bytes)?;
                dest
            };

            record_exported_file(&final_path);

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

#[cfg(not(mobile))]
fn validate_reveal_candidate(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Exported file path is empty".to_string());
    }
    if is_unc_path(trimmed) {
        return Err("Refusing to reveal UNC network path".to_string());
    }
    let file_path = PathBuf::from(trimmed);
    let Ok(canonical) = fs::canonicalize(&file_path) else {
        if is_recently_exported_file(&file_path) {
            return Err("Exported file no longer exists on disk".to_string());
        }
        return Err("Path is not a recently exported file".to_string());
    };
    if !is_recently_exported_file(&canonical) {
        return Err("Path is not a recently exported file".to_string());
    }
    if !canonical.is_file() {
        return Err("Exported file no longer exists on disk".to_string());
    }
    Ok(canonical)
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
        tokio::task::spawn_blocking(move || {
            let canonical = validate_reveal_candidate(&path)?;
            reveal_path_in_os_file_manager(&canonical)
        })
        .await
        .map_err(|err| format!("Reveal file task failed: {err}"))?
    }
}

#[cfg(target_os = "macos")]
fn reveal_path_in_os_file_manager(path: &Path) -> Result<bool, String> {
    std::process::Command::new("/usr/bin/open")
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
    std::process::Command::new(windows_system_root().join("explorer.exe"))
        .arg(format!("/select,{cleaned}"))
        .status()
        .map(|_| true)
        .map_err(|err| format!("Failed to reveal file in Explorer: {err}"))
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn reveal_path_in_os_file_manager(path: &Path) -> Result<bool, String> {
    let dir = path.parent().unwrap_or(path);
    let xdg_open = resolve_linux_bin(&["/usr/bin/xdg-open", "/bin/xdg-open"], "xdg-open");
    std::process::Command::new(xdg_open)
        .arg("--")
        .arg(dir)
        .status()
        .map(|s| s.success())
        .map_err(|err| format!("Failed to open containing folder: {err}"))
}

#[cfg(all(test, not(mobile)))]
mod tests {
    use super::{
        active_export_dialog_pid, cancel_active_export_dialog, ensure_extension,
        filter_spec_for_mime, is_unc_path, record_exported_file, run_tracked_dialog_command,
        sanitize_export_filename, validate_reveal_candidate, write_export_file_atomic,
        MAX_EXPORT_BASE64_BYTES, MAX_EXPORT_BYTES,
    };
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    #[test]
    fn cancel_active_export_dialog_terminates_blocked_child_cleanly() {
        let handle = std::thread::spawn(|| {
            let mut cmd = Command::new("/bin/sleep");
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
    fn sanitize_export_filename_strips_traversal_commas_and_enforces_extension() {
        assert_eq!(
            sanitize_export_filename("../../etc/passwd", "pdf"),
            "etc-passwd.pdf"
        );
        assert_eq!(
            sanitize_export_filename("Arch: v2 / prod?.png", "png"),
            "Arch- v2 - prod-.png"
        );
        assert_eq!(
            sanitize_export_filename("foo,bar,baz.pdf", "pdf"),
            "foo-bar-baz.pdf"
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
    fn filter_spec_and_ensure_extension_enforce_strict_allowlist() {
        assert_eq!(
            filter_spec_for_mime("application/pdf", "a.bin").unwrap(),
            ("PDF Document", "pdf")
        );
        assert_eq!(
            filter_spec_for_mime("image/png", "a.bin").unwrap(),
            ("PNG Image", "png")
        );
        assert_eq!(
            filter_spec_for_mime("application/octet-stream", "chart.png").unwrap(),
            ("PNG Image", "png")
        );
        assert_eq!(
            filter_spec_for_mime("text/plain; charset=utf-8", "notes.txt").unwrap(),
            ("Text Document", "txt")
        );
        assert_eq!(
            filter_spec_for_mime("application/json", "data.json").unwrap(),
            ("JSON Document", "json")
        );
        assert_eq!(
            filter_spec_for_mime(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                "deck.pptx"
            )
            .unwrap(),
            ("PowerPoint Presentation", "pptx")
        );
        assert_eq!(
            filter_spec_for_mime("text/html;charset=utf-8", "deck.html").unwrap(),
            ("HTML Document", "html")
        );

        // Executable / unknown types must be rejected
        assert!(filter_spec_for_mime("application/x-sh", "evil.sh").is_err());
        assert!(filter_spec_for_mime("application/octet-stream", "evil.sh").is_err());
        assert!(filter_spec_for_mime("application/octet-stream", "evil.desktop").is_err());
        assert!(filter_spec_for_mime("application/octet-stream", "evil.AppImage").is_err());
        assert!(filter_spec_for_mime("application/x-msdownload", "evil.exe").is_err());
        assert!(filter_spec_for_mime("application/x-sh", "disguised.pdf").is_err());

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

    #[test]
    fn reveal_candidate_rejects_unc_and_unrecorded_paths_uniformly() {
        assert!(is_unc_path(r"\\attacker.example\share\file.pdf"));
        assert!(is_unc_path("//attacker.example/share/file.pdf"));
        assert!(!is_unc_path("/tmp/normal.pdf"));

        let unc_err = validate_reveal_candidate(r"\\attacker.example\share\file.pdf").unwrap_err();
        assert!(unc_err.contains("UNC"));

        // Existing non-exported file and missing non-exported file return the exact same error
        let dir = std::env::temp_dir().join(format!("mdt-export-reveal-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("not-exported.pdf");
        std::fs::write(&existing, b"secret").unwrap();
        let missing = dir.join("does-not-exist.pdf");

        let err_existing = validate_reveal_candidate(&existing.to_string_lossy()).unwrap_err();
        let err_missing = validate_reveal_candidate(&missing.to_string_lossy()).unwrap_err();
        assert_eq!(err_existing, err_missing);

        // After recording an exported file, it is allowed
        let exported = dir.join("exported.pdf");
        write_export_file_atomic(&exported, b"%PDF-1.7").unwrap();
        record_exported_file(&exported);
        let validated = validate_reveal_candidate(&exported.to_string_lossy()).unwrap();
        assert_eq!(validated, std::fs::canonicalize(&exported).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_pre_decode_limit_matches_max_export_bytes() {
        assert!(MAX_EXPORT_BASE64_BYTES >= (MAX_EXPORT_BYTES / 3) * 4);
        assert!(MAX_EXPORT_BASE64_BYTES <= MAX_EXPORT_BYTES * 2);
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    #[test]
    fn linux_fallback_write_rejects_dangling_symlinks_and_writes_uniquely() {
        use super::write_unique_export_file_in_dir;
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("mdt-export-symlink-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let target = dir.join("victim-target.txt");
        let link = dir.join("note.pdf");
        symlink(&target, &link).unwrap();

        // Must NOT follow the dangling symlink; must atomically pick note-1.pdf instead.
        let saved = write_unique_export_file_in_dir(&dir, "note.pdf", b"%PDF-1.7").unwrap();
        assert_eq!(saved, dir.join("note-1.pdf"));
        assert!(!target.exists(), "dangling symlink target must never be created");
        assert_eq!(std::fs::read(&saved).unwrap(), b"%PDF-1.7");

        // Atomic write also refuses to overwrite an existing symlink directly.
        assert!(write_export_file_atomic(&link, b"evil").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
