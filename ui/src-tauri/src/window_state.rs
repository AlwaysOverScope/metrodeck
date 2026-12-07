//! Persistent desktop window position, size, and maximize/fullscreen state (`window-state.json`).
//!
//! Saves the last valid normal (non-maximized, non-minimized) window bounds plus maximized /
//! fullscreen flags so MetroDeck reopens where the user left it across Windows, macOS, and Linux,
//! while clamping safely back onto an active display if an external monitor was disconnected.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Matches `minWidth` / `minHeight` in `tauri.conf.json`.
pub const MIN_WINDOW_WIDTH: u32 = 380;
pub const MIN_WINDOW_HEIGHT: u32 = 640;

const WINDOW_STATE_FILENAME: &str = "window-state.json";
const SAVE_DEBOUNCE_MS: u64 = 350;
/// Minimum visible overlap (px) required on a connected monitor so a restored window is never stranded off-screen.
const MIN_VISIBLE_OVERLAP_X: i64 = 120;
const MIN_VISIBLE_OVERLAP_Y: i64 = 80;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedWindowState {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl MonitorRect {
    fn right(self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    fn bottom(self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }
}

/// Sanitize saved window bounds against connected displays:
/// - Enforces minimum dimensions (`MIN_WINDOW_WIDTH x MIN_WINDOW_HEIGHT`).
/// - Preserves exact multi-monitor coordinates (including negative coordinates on left/top displays)
///   whenever the window's titlebar/body has sufficient visible overlap with any connected monitor.
/// - If the previous monitor was disconnected or coordinates are off-screen, re-centers the window
///   on `primary` (or the first available monitor) while preserving the saved width/height clamped
///   to that display's bounds.
pub fn sanitize_window_bounds(
    saved: &SavedWindowState,
    monitors: &[MonitorRect],
    primary: Option<MonitorRect>,
) -> SavedWindowState {
    let mut width = saved.width.max(MIN_WINDOW_WIDTH);
    let mut height = saved.height.max(MIN_WINDOW_HEIGHT);
    let mut x = saved.x;
    let mut y = saved.y;

    if !monitors.is_empty() {
        let win_left = i64::from(x);
        let win_top = i64::from(y);
        let win_right = win_left + i64::from(width);
        let win_bottom = win_top + i64::from(height);

        // Require meaningful body overlap AND the top titlebar edge (`y`) to sit within a connected
        // display vertically so the frameless titlebar can always be reached and dragged.
        let visible_on_any = monitors.iter().any(|m| {
            let overlap_x = (win_right.min(m.right()) - win_left.max(i64::from(m.x))).max(0);
            let overlap_y = (win_bottom.min(m.bottom()) - win_top.max(i64::from(m.y))).max(0);
            let titlebar_reachable = win_top >= i64::from(m.y) - 16 && win_top < m.bottom() - 40;
            overlap_x >= MIN_VISIBLE_OVERLAP_X
                && overlap_y >= MIN_VISIBLE_OVERLAP_Y
                && titlebar_reachable
        });

        if !visible_on_any {
            let target = primary.unwrap_or(monitors[0]);
            // Keep the user's preferred size when possible, clamped to fit the target monitor.
            let max_w = target.width.max(MIN_WINDOW_WIDTH);
            let max_h = target.height.max(MIN_WINDOW_HEIGHT);
            width = width.min(max_w);
            height = height.min(max_h);

            let offset_x = (i64::from(target.width) - i64::from(width)).max(0) / 2;
            let offset_y = (i64::from(target.height) - i64::from(height)).max(0) / 2;
            x = (i64::from(target.x) + offset_x).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32;
            y = (i64::from(target.y) + offset_y).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32;
        }
    }

    SavedWindowState {
        x,
        y,
        width,
        height,
        maximized: saved.maximized,
        fullscreen: saved.fullscreen,
    }
}

/// Merge a live window geometry/state observation into the tracked `SavedWindowState`.
///
/// - Completely ignores minimized windows (Windows reports `(-32000, -32000)` / `0x0` when minimized).
/// - When maximized or fullscreen, updates only the `maximized` / `fullscreen` flags so the user's
///   normal (restored) window size and position are preserved.
/// - When normal, updates `x, y, width, height` only if dimensions meet `MIN_WINDOW_WIDTH x MIN_WINDOW_HEIGHT`.
pub fn merge_window_observation(
    prev: Option<&SavedWindowState>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
) -> Option<SavedWindowState> {
    if minimized {
        return prev.cloned();
    }

    if maximized || fullscreen {
        if let Some(existing) = prev {
            return Some(SavedWindowState {
                x: existing.x,
                y: existing.y,
                width: existing.width,
                height: existing.height,
                maximized,
                fullscreen,
            });
        }
        // First-ever observation happens to be maximized/fullscreen: record valid fallback bounds.
        if width >= MIN_WINDOW_WIDTH && height >= MIN_WINDOW_HEIGHT {
            return Some(SavedWindowState {
                x,
                y,
                width,
                height,
                maximized,
                fullscreen,
            });
        }
        return None;
    }

    if width < MIN_WINDOW_WIDTH || height < MIN_WINDOW_HEIGHT {
        return prev.cloned();
    }

    Some(SavedWindowState {
        x,
        y,
        width,
        height,
        maximized: false,
        fullscreen: false,
    })
}

pub fn load_state_from_path(path: &Path) -> Option<SavedWindowState> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: SavedWindowState = serde_json::from_str(&raw).ok()?;
    if parsed.width == 0 || parsed.height == 0 {
        return None;
    }
    Some(parsed)
}

pub fn save_state_to_path(path: &Path, state: &SavedWindowState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create window state dir failed: {e}"))?;
    }
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("serialize window state failed: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write window state tmp failed: {e}"))?;
    // On Windows, `rename` fails if the destination exists; fall back to direct overwrite.
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        fs::write(path, serde_json::to_string_pretty(state).unwrap_or_default())
            .map_err(|e| format!("write window state failed: {e}"))?;
    }
    Ok(())
}

mod tauri_runtime {
    use super::*;
    use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WindowEvent};

    pub struct ManagedWindowState {
        path: PathBuf,
        current: Mutex<Option<SavedWindowState>>,
        save_gen: AtomicU64,
    }

    impl ManagedWindowState {
        fn new(path: PathBuf, initial: Option<SavedWindowState>) -> Self {
            Self {
                path,
                current: Mutex::new(initial),
                save_gen: AtomicU64::new(0),
            }
        }

        fn flush(&self) {
            let snapshot = self.current.lock().ok().and_then(|g| g.clone());
            if let Some(state) = snapshot {
                let _ = save_state_to_path(&self.path, &state);
            }
        }
    }

    fn resolve_state_path(app: &AppHandle) -> Option<PathBuf> {
        let dir = app
            .path()
            .app_config_dir()
            .or_else(|_| app.path().app_data_dir())
            .ok()?;
        Some(dir.join(WINDOW_STATE_FILENAME))
    }

    fn collect_monitors(win: &WebviewWindow) -> (Vec<MonitorRect>, Option<MonitorRect>) {
        let monitors = win
            .available_monitors()
            .unwrap_or_default()
            .into_iter()
            .map(|m| MonitorRect {
                x: m.position().x,
                y: m.position().y,
                width: m.size().width,
                height: m.size().height,
            })
            .collect();
        let primary = win.primary_monitor().ok().flatten().map(|m| MonitorRect {
            x: m.position().x,
            y: m.position().y,
            width: m.size().width,
            height: m.size().height,
        });
        (monitors, primary)
    }

    fn capture_window_state(win: &WebviewWindow, prev: Option<&SavedWindowState>) -> Option<SavedWindowState> {
        let minimized = win.is_minimized().unwrap_or(false);
        let maximized = win.is_maximized().unwrap_or(false);
        let fullscreen = win.is_fullscreen().unwrap_or(false);
        let pos = win.outer_position().ok()?;
        let size = win.inner_size().ok()?;
        merge_window_observation(
            prev,
            pos.x,
            pos.y,
            size.width,
            size.height,
            minimized,
            maximized,
            fullscreen,
        )
    }

    /// Restore the saved `main` window geometry/state before showing it (zero flicker),
    /// then attach move/resize/close listeners to persist future changes automatically.
    pub fn init(app: &AppHandle) {
        let Some(win) = app.get_webview_window("main") else {
            return;
        };

        let Some(state_path) = resolve_state_path(app) else {
            let _ = win.show();
            let _ = win.set_focus();
            return;
        };

        let restored = load_state_from_path(&state_path).map(|saved| {
            let (monitors, primary) = collect_monitors(&win);
            let safe = sanitize_window_bounds(&saved, &monitors, primary);
            // Position first so cross-DPI monitor transitions settle before applying physical size.
            let _ = win.set_position(PhysicalPosition::new(safe.x, safe.y));
            let _ = win.set_size(PhysicalSize::new(safe.width, safe.height));
            if safe.fullscreen {
                let _ = win.set_fullscreen(true);
            } else if safe.maximized {
                let _ = win.maximize();
            }
            safe
        });

        let _ = win.show();
        let _ = win.set_focus();

        let initial = restored.or_else(|| capture_window_state(&win, None));
        let tracker = Arc::new(ManagedWindowState::new(state_path, initial));
        app.manage(tracker.clone());

        let win_for_events = win.clone();
        let tracker_for_events = tracker.clone();
        win.on_window_event(move |event| match event {
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                let updated = {
                    let Ok(mut guard) = tracker_for_events.current.lock() else {
                        return;
                    };
                    let next = capture_window_state(&win_for_events, guard.as_ref());
                    if next.is_some() && next != *guard {
                        *guard = next;
                        true
                    } else {
                        false
                    }
                };
                if updated {
                    let my_gen = tracker_for_events.save_gen.fetch_add(1, Ordering::SeqCst) + 1;
                    let tracker_debounced = tracker_for_events.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(SAVE_DEBOUNCE_MS));
                        if tracker_debounced.save_gen.load(Ordering::SeqCst) == my_gen {
                            tracker_debounced.flush();
                        }
                    });
                }
            }
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed => {
                if let Ok(mut guard) = tracker_for_events.current.lock() {
                    if let Some(next) = capture_window_state(&win_for_events, guard.as_ref()) {
                        *guard = Some(next);
                    }
                }
                tracker_for_events.flush();
            }
            _ => {}
        });
    }

    /// Flush the latest window geometry synchronously on app exit (e.g. tray Quit / Cmd+Q).
    pub fn flush_on_exit(app: &AppHandle) {
        if let Some(tracker) = app.try_state::<Arc<ManagedWindowState>>() {
            tracker.flush();
        }
    }
}

pub use tauri_runtime::{flush_on_exit, init};

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(x: i32, y: i32, width: u32, height: u32) -> MonitorRect {
        MonitorRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn sanitize_preserves_valid_primary_and_negative_secondary_monitor_bounds() {
        let primary = mon(0, 0, 2560, 1440);
        let left_display = mon(-1920, 0, 1920, 1080);
        let monitors = vec![primary, left_display];

        let on_left = SavedWindowState {
            x: -1700,
            y: 80,
            width: 1500,
            height: 920,
            maximized: false,
            fullscreen: false,
        };
        assert_eq!(
            sanitize_window_bounds(&on_left, &monitors, Some(primary)),
            on_left
        );
    }

    #[test]
    fn sanitize_recenters_when_external_monitor_was_disconnected() {
        let primary = mon(0, 0, 1920, 1080);
        let monitors = vec![primary];

        // Window was previously on a disconnected right-hand 4K monitor.
        let offscreen = SavedWindowState {
            x: 2600,
            y: 120,
            width: 2400,
            height: 1400,
            maximized: false,
            fullscreen: false,
        };
        let fixed = sanitize_window_bounds(&offscreen, &monitors, Some(primary));
        // Clamped to primary display size and centered at (0, 0)
        assert_eq!(fixed.width, 1920);
        assert_eq!(fixed.height, 1080);
        assert_eq!(fixed.x, 0);
        assert_eq!(fixed.y, 0);

        // Smaller offscreen window keeps its preferred size and centers on primary.
        let smaller_offscreen = SavedWindowState {
            x: -2000,
            y: 100,
            width: 1400,
            height: 900,
            maximized: true,
            fullscreen: false,
        };
        let fixed2 = sanitize_window_bounds(&smaller_offscreen, &monitors, Some(primary));
        assert_eq!(fixed2.width, 1400);
        assert_eq!(fixed2.height, 900);
        assert_eq!(fixed2.x, 260);
        assert_eq!(fixed2.y, 90);
        assert!(fixed2.maximized);
    }

    #[test]
    fn sanitize_enforces_minimum_dimensions() {
        let primary = mon(0, 0, 1920, 1080);
        let tiny = SavedWindowState {
            x: 100,
            y: 100,
            width: 120,
            height: 200,
            maximized: false,
            fullscreen: false,
        };
        let fixed = sanitize_window_bounds(&tiny, &[primary], Some(primary));
        assert_eq!(fixed.width, MIN_WINDOW_WIDTH);
        assert_eq!(fixed.height, MIN_WINDOW_HEIGHT);
    }

    #[test]
    fn merge_observation_preserves_normal_bounds_when_maximized_or_minimized() {
        let normal = SavedWindowState {
            x: 180,
            y: 90,
            width: 1600,
            height: 980,
            maximized: false,
            fullscreen: false,
        };

        // Maximizing should NOT overwrite normal x/y/width/height with (-8, -8, 2560, 1440)
        let maxed = merge_window_observation(
            Some(&normal),
            -8,
            -8,
            2560,
            1440,
            false,
            true,
            false,
        )
        .unwrap();
        assert_eq!(maxed.x, 180);
        assert_eq!(maxed.y, 90);
        assert_eq!(maxed.width, 1600);
        assert_eq!(maxed.height, 980);
        assert!(maxed.maximized);
        assert!(!maxed.fullscreen);

        // Minimizing on Windows reports (-32000, -32000, 0, 0): must leave state untouched
        let minimized = merge_window_observation(
            Some(&maxed),
            -32000,
            -32000,
            0,
            0,
            true,
            false,
            false,
        )
        .unwrap();
        assert_eq!(minimized, maxed);

        // Unmaximizing to a new normal size updates geometry and clears maximized flag
        let resized = merge_window_observation(
            Some(&maxed),
            220,
            110,
            1720,
            1020,
            false,
            false,
            false,
        )
        .unwrap();
        assert_eq!(resized.x, 220);
        assert_eq!(resized.y, 110);
        assert_eq!(resized.width, 1720);
        assert_eq!(resized.height, 1020);
        assert!(!resized.maximized);
    }

    #[test]
    fn save_and_load_roundtrip_and_corrupt_json_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "metrodeck-win-state-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(WINDOW_STATE_FILENAME);

        let expected = SavedWindowState {
            x: 240,
            y: 120,
            width: 1680,
            height: 1020,
            maximized: true,
            fullscreen: false,
        };
        save_state_to_path(&path, &expected).expect("save window state");
        let loaded = load_state_from_path(&path).expect("load window state");
        assert_eq!(loaded, expected);

        // Corrupt JSON fails gracefully to None
        fs::write(&path, "{not-valid-json").unwrap();
        assert_eq!(load_state_from_path(&path), None);

        // Zero-dimension saved state is rejected
        fs::write(
            &path,
            r#"{"x":0,"y":0,"width":0,"height":0,"maximized":false,"fullscreen":false}"#,
        )
        .unwrap();
        assert_eq!(load_state_from_path(&path), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
