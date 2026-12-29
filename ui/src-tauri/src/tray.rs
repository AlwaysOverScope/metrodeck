//! Menu bar (macOS) / system tray (Windows, Linux) icon showing MetroDeck Core status.
//!
//! Default lifecycle: quitting MetroDeck stops the Core daemon it started. "Host mode"
//! hands the daemon to the OS service manager so it starts at login and keeps running
//! after the app quits.

use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager, Wry};

use crate::daemon_supervisor;

/// Frontend event fired after the tray changes Core state (start/stop/host mode).
pub const CORE_STATUS_EVENT: &str = "metrodeck://core-status-changed";

const USE_TEMPLATE: bool = cfg!(target_os = "macos");

fn icon(running: bool) -> Image<'static> {
    let bytes: &'static [u8] = match (USE_TEMPLATE, running) {
        (true, true) => include_bytes!("../icons/tray/tray-running-template.png"),
        (true, false) => include_bytes!("../icons/tray/tray-stopped-template.png"),
        (false, true) => include_bytes!("../icons/tray/tray-running-color.png"),
        (false, false) => include_bytes!("../icons/tray/tray-stopped-color.png"),
    };
    Image::from_bytes(bytes).expect("bundled tray icon is a valid PNG")
}

struct TrayItems {
    tray: TrayIcon<Wry>,
    status: MenuItem<Wry>,
    start: MenuItem<Wry>,
    stop: MenuItem<Wry>,
    restart: MenuItem<Wry>,
    host_mode: CheckMenuItem<Wry>,
}

pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let status = MenuItem::with_id(app, "core-status", "MetroDeck Core: checking…", false, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Open MetroDeck", true, None::<&str>)?;
    let start = MenuItem::with_id(app, "core-start", "Start Core", false, None::<&str>)?;
    let stop = MenuItem::with_id(app, "core-stop", "Stop Core", false, None::<&str>)?;
    let restart = MenuItem::with_id(app, "core-restart", "Restart Core", false, None::<&str>)?;
    let host_mode = CheckMenuItem::with_id(
        app,
        "host-mode",
        "Host Mode: Keep Core Running After Quit",
        true,
        false,
        None::<&str>,
    )?;
    let logs = MenuItem::with_id(app, "core-logs", "Open Core Logs", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit MetroDeck", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &status,
            &PredefinedMenuItem::separator(app)?,
            &open,
            &PredefinedMenuItem::separator(app)?,
            &start,
            &stop,
            &restart,
            &PredefinedMenuItem::separator(app)?,
            &host_mode,
            &logs,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    let builder = TrayIconBuilder::with_id("metrodeck-core");
    let builder = if USE_TEMPLATE {
        builder.icon_templated(icon(false))
    } else {
        builder.icon(icon(false))
    };
    let tray = builder
        .tooltip("MetroDeck Core")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| handle_menu(app, event.id.as_ref()))
        .build(app)?;

    app.manage(TrayItems {
        tray,
        status,
        start,
        stop,
        restart,
        host_mode,
    });

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // Let startup daemon auto-ensure launch first so the tray never competes with cold boot.
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            refresh(&handle).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    Ok(())
}

async fn refresh(app: &AppHandle) {
    let Ok(snap) = tauri::async_runtime::spawn_blocking(daemon_supervisor::tray_snapshot).await else {
        return;
    };
    let Some(items) = app.try_state::<TrayItems>() else {
        return;
    };
    let label = if snap.running {
        format!(
            "MetroDeck Core running{} · {}{}",
            snap.version.as_deref().map(|v| format!(" v{v}")).unwrap_or_default(),
            snap.bind_addr,
            if snap.host_mode { " · Host mode" } else { "" }
        )
    } else {
        format!("MetroDeck Core stopped · {}", snap.detail)
    };
    let _ = items.status.set_text(&label);
    let _ = items.start.set_enabled(!snap.running);
    let _ = items.stop.set_enabled(snap.running);
    let _ = items.restart.set_enabled(snap.running);
    let _ = items.host_mode.set_enabled(snap.host_mode_supported);
    let _ = items.host_mode.set_checked(snap.host_mode);
    let _ = if USE_TEMPLATE {
        items.tray.set_icon_templated(Some(icon(snap.running)))
    } else {
        items.tray.set_icon(Some(icon(snap.running)))
    };
    let _ = items.tray.set_tooltip(Some(&label));
}

/// Runs a blocking Core action off the main thread, then refreshes the tray and UI.
fn run_core_action<F>(app: &AppHandle, busy: &str, action: F)
where
    F: FnOnce() -> Result<daemon_supervisor::DaemonSupervisorStatus, String> + Send + 'static,
{
    if let Some(items) = app.try_state::<TrayItems>() {
        let _ = items.status.set_text(busy);
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = tauri::async_runtime::spawn_blocking(action).await;
        let error = match result {
            Ok(Ok(_)) => None,
            Ok(Err(e)) => Some(e),
            Err(e) => Some(e.to_string()),
        };
        refresh(&handle).await;
        if let Some(err) = &error {
            if let Some(items) = handle.try_state::<TrayItems>() {
                let _ = items.status.set_text(format!("Core error: {err}"));
            }
        }
        let _ = handle.emit(CORE_STATUS_EVENT, error);
    });
}

fn handle_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }
        "core-start" => run_core_action(app, "Starting MetroDeck Core…", daemon_supervisor::tray_start),
        "core-stop" => run_core_action(app, "Stopping MetroDeck Core…", daemon_supervisor::tray_stop),
        "core-restart" => {
            run_core_action(app, "Restarting MetroDeck Core…", daemon_supervisor::tray_restart)
        }
        "host-mode" => {
            // The check item toggles itself on click; derive intent from saved config instead.
            let enable = !daemon_supervisor::tray_snapshot().host_mode;
            run_core_action(
                app,
                if enable { "Turning on Host mode…" } else { "Turning off Host mode…" },
                move || daemon_supervisor::tray_set_host_mode(enable),
            );
        }
        "core-logs" => {
            let _ = daemon_supervisor::open_daemon_logs();
        }
        "quit" => app.exit(0),
        _ => {}
    }
}
