//! Native OS desktop notifications for macOS, Windows, and Linux without external runtime plugins.
//!
//! Security & UX invariants:
//! - Agent-provided `title` and `body` are sanitized (control chars stripped, bounded lengths) and
//!   NEVER interpolated into shell/AppleScript/PowerShell source code (passed strictly as argv or
//!   environment variables).
//! - OS toast audio is kept silent because MetroDeck plays its own user-configurable chime so the
//!   user never hears overlapping double alerts.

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

        tokio::task::spawn_blocking(move || dispatch_os_notification(&final_title, &clean_body, is_urgent))
            .await
            .unwrap_or(false)
    }
}

#[cfg(target_os = "macos")]
fn dispatch_os_notification(title: &str, body: &str, _urgent: bool) -> bool {
    std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            "--",
            title,
            body,
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn dispatch_os_notification(title: &str, body: &str, _urgent: bool) -> bool {
    use std::os::windows::process::CommandExt;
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

    std::process::Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", PS_SCRIPT])
        .env("METRODECK_NOTIFY_TITLE", title)
        .env("METRODECK_NOTIFY_BODY", body)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn dispatch_os_notification(title: &str, body: &str, urgent: bool) -> bool {
    let urgency = if urgent { "critical" } else { "normal" };
    std::process::Command::new("notify-send")
        .args([
            "--app-name=MetroDeck",
            "--urgency",
            urgency,
            "--",
            title,
            body,
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(all(test, not(mobile)))]
mod tests {
    use super::sanitize_notification_text;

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
}
