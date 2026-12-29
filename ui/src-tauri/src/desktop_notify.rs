//! Native OS desktop notifications for macOS, Windows, and Linux without external runtime plugins.
//!
//! Security & UX invariants:
//! - Agent-provided `title` and `body` are sanitized (control chars stripped, bounded lengths) and
//!   NEVER interpolated into shell/AppleScript/PowerShell source code (passed strictly as argv or
//!   environment variables).
//! - OS toast audio is kept silent because MetroDeck plays its own user-configurable chime so the
//!   user never hears overlapping double alerts.
//! - Concurrency is bounded (`MAX_CONCURRENT_NOTIFICATIONS`) and each OS notifier process is capped
//!   with a hard timeout so rapid notifications cannot flood or stall desktop processes.

#[cfg(not(mobile))]
use std::process::{Command, Stdio};
#[cfg(not(mobile))]
use std::sync::{Arc, OnceLock};
#[cfg(not(mobile))]
use std::time::{Duration, Instant};

#[cfg(not(mobile))]
const MAX_CONCURRENT_NOTIFICATIONS: usize = 2;
#[cfg(not(mobile))]
const NOTIFY_CHILD_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(mobile))]
fn notify_semaphore() -> &'static Arc<tokio::sync::Semaphore> {
    static SEM: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_NOTIFICATIONS)))
}

#[cfg(not(mobile))]
fn sanitize_notification_text(raw: &str, max_chars: usize, allow_newlines: bool) -> String {
    raw.chars()
        .filter(|c| !c.is_control() || (allow_newlines && *c == '\n'))
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

#[cfg(not(mobile))]
fn run_command_with_timeout(cmd: &mut Command, timeout: Duration) -> bool {
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[tauri::command]
pub async fn send_desktop_notification(
    title: String,
    body: String,
    urgent: Option<bool>,
) -> bool {
    #[cfg(mobile)]
    {
        let _ = (title, body, urgent);
        return false;
    }

    #[cfg(not(mobile))]
    {
        let clean_title = sanitize_notification_text(&title, 140, false);
        let clean_body = sanitize_notification_text(&body, 400, true);
        let is_urgent = urgent.unwrap_or(false);
        if clean_title.is_empty() && clean_body.is_empty() {
            return false;
        }
        let final_title = if clean_title.is_empty() {
            "MetroDeck".to_string()
        } else {
            clean_title
        };

        // Drop/coalesce excess rapid notifications rather than spawning unbounded OS processes.
        let Ok(permit) = Arc::clone(notify_semaphore()).try_acquire_owned() else {
            return false;
        };

        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            dispatch_os_notification(&final_title, &clean_body, is_urgent)
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(target_os = "macos")]
fn dispatch_os_notification(title: &str, body: &str, _urgent: bool) -> bool {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args([
        "-e",
        "on run argv",
        "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)",
        "-e",
        "end run",
        "--",
        title,
        body,
    ]);
    run_command_with_timeout(&mut cmd, NOTIFY_CHILD_TIMEOUT)
}

#[cfg(target_os = "windows")]
fn dispatch_os_notification(title: &str, body: &str, _urgent: bool) -> bool {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // Static script reads title/body strictly from environment variables and XML-escapes them.
    const PS_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
$t = [System.Security.SecurityElement]::Escape($env:METRODECK_NOTIFY_TITLE)
$b = [System.Security.SecurityElement]::Escape($env:METRODECK_NOTIFY_BODY)
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$t</text><text>$b</text></binding></visual><audio silent='true'/></toast>")
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
$appId = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show($toast)
"#;

    let root = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let ps = root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");

    let mut cmd = Command::new(ps);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", PS_SCRIPT])
        .env("METRODECK_NOTIFY_TITLE", title)
        .env("METRODECK_NOTIFY_BODY", body);
    run_command_with_timeout(&mut cmd, NOTIFY_CHILD_TIMEOUT)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn dispatch_os_notification(title: &str, body: &str, urgent: bool) -> bool {
    let urgency = if urgent { "critical" } else { "normal" };
    let bin = if std::path::Path::new("/usr/bin/notify-send").is_file() {
        "/usr/bin/notify-send"
    } else {
        "notify-send"
    };
    let mut cmd = Command::new(bin);
    cmd.args([
        "--app-name=MetroDeck",
        "--urgency",
        urgency,
        "--",
        title,
        body,
    ]);
    run_command_with_timeout(&mut cmd, NOTIFY_CHILD_TIMEOUT)
}

#[cfg(all(test, not(mobile)))]
mod tests {
    use super::{
        notify_semaphore, run_command_with_timeout, sanitize_notification_text,
        MAX_CONCURRENT_NOTIFICATIONS,
    };
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn sanitize_strips_control_chars_and_bounds_length() {
        assert_eq!(
            sanitize_notification_text("  Build\x00 done\x07\nnow  ", 140, false),
            "Build donenow"
        );
        assert_eq!(
            sanitize_notification_text("Line 1\nLine 2\x1b[31m", 140, true),
            "Line 1\nLine 2[31m"
        );
        assert_eq!(sanitize_notification_text(&"a".repeat(200), 10, false).len(), 10);
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_kills_hung_child_promptly() {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30");
        let start = Instant::now();
        let ok = run_command_with_timeout(&mut cmd, Duration::from_millis(120));
        assert!(!ok, "timed-out notification command must report failure");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "timed-out child must be killed promptly"
        );
    }

    #[test]
    fn semaphore_caps_concurrent_notifications() {
        let sem = notify_semaphore();
        let mut permits = Vec::new();
        for _ in 0..MAX_CONCURRENT_NOTIFICATIONS {
            permits.push(sem.try_acquire().expect("expected available permit"));
        }
        assert!(
            sem.try_acquire().is_err(),
            "excess concurrent notifications must be dropped/coalesced"
        );
        drop(permits);
    }
}
