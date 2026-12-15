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
const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;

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
fn pick_save_path(title: &str, filename: &str, _filter_label: &str, _ext: &str) -> Result<Option<PathBuf>, String> {
    let output = std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "set promptText to item 1 of argv",
            "-e",
            "set defaultName to item 2 of argv",
            "-e",
            "set chosenFile to choose file name with prompt promptText default name defaultName default location (path to downloads folder)",
            "-e",
            "return POSIX path of chosenFile",
            "-e",
            "end run",
            "--",
            title,
            filename,
        ])
        .output()
        .map_err(|err| format!("Failed to open macOS Save As dialog: {err}"))?;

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
fn pick_save_path(title: &str, filename: &str, filter_label: &str, ext: &str) -> Result<Option<PathBuf>, String> {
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
$dlg = New-Object System.Windows.Forms.SaveFileDialog
$dlg.Title = $env:METRODECK_EXPORT_TITLE
$dlg.FileName = $env:METRODECK_EXPORT_FILENAME
$dlg.Filter = $env:METRODECK_EXPORT_FILTER
$dlg.OverwritePrompt = $true
$dlg.AddExtension = $true
$downloads = Join-Path $env:USERPROFILE 'Downloads'
if (Test-Path $downloads) { $dlg.InitialDirectory = $downloads }
$res = $dlg.ShowDialog()
if ($res -eq [System.Windows.Forms.DialogResult]::OK) {
  [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
  Write-Output $dlg.FileName
}
"#;

    let output = std::process::Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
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
        .output()
        .map_err(|err| format!("Failed to open Windows Save As dialog: {err}"))?;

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
fn pick_save_path(title: &str, filename: &str, filter_label: &str, ext: &str) -> Result<Option<PathBuf>, String> {
    let downloads = resolve_downloads_dir();
    let initial = downloads.join(filename);
    let initial_str = initial.to_string_lossy().to_string();

    let mut zenity = std::process::Command::new("zenity");
    zenity.args([
        "--file-selection",
        "--save",
        "--confirm-overwrite",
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
    match zenity.output() {
        Ok(out) => {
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
    match std::process::Command::new("kdialog")
        .args(["--title", title, "--getsavefilename", &initial_str, &kdialog_filter])
        .output()
    {
        Ok(out) => {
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
pub async fn save_exported_file(
    default_filename: String,
    mime_type: String,
    content_base64: String,
) -> Result<SaveExportedFileResult, String> {
    #[cfg(mobile)]
    {
        let _ = (default_filename, mime_type, content_base64);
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

        let dialog_title = format!("Save {filter_label}");
        let byte_length = bytes.len();

        tokio::task::spawn_blocking(move || {
            let chosen = pick_save_path(&dialog_title, &safe_filename, filter_label, ext)?;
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
    use super::{ensure_extension, filter_spec_for_mime, sanitize_export_filename};
    use std::path::PathBuf;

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
