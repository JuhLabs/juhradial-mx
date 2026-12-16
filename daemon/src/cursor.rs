//! Cursor position query module
//!
//! Provides cross-protocol cursor position retrieval for Wayland and X11.
//! Supports Hyprland (wlroots), KDE Plasma (KWin), and X11 environments.

use std::process::Command;

/// KWin JavaScript used by KDE Wayland input paths to show the menu at the
/// cursor in the coordinate space expected by the XWayland/Qt overlay.
///
/// KWin reports `workspace.cursorPos` in logical pixels, which is the same
/// device-independent space the overlay's `QWidget.move()` uses (Qt point space
/// on the xcb/XWayland platform), so the position is passed through unchanged.
///
/// Earlier builds applied a devicePixelRatio correction here: multiplying
/// overshot the cursor down-right at fractional scaling, and dividing overshot
/// up-left, with the error growing proportional to distance from the origin in
/// each case. Identity (no scaling) is what lands the menu on the cursor on
/// Plasma 6 Wayland; at 100% scaling all three are equivalent.
pub const KWIN_CURSOR_SCRIPT: &str = r#"
var pos = workspace.cursorPos;
callDBus("org.kde.juhradialmx", "/org/kde/juhradialmx/Daemon",
         "org.kde.juhradialmx.Daemon", "ShowMenuAtCursor",
         Math.round(pos.x),
         Math.round(pos.y));
"#;

/// Persistent KWin script reporting a monitor-switch haptic whenever the
/// screen under the cursor changes.
///
/// `workspace.cursorPosChanged` fires on every pointer motion, but the
/// `lastScreen` dedup below means `callDBus` (the actually expensive part)
/// only runs on a real crossing - cheap enough to leave connected for the
/// life of the session, unlike a per-tick poll. The `lastScreen !== null`
/// guard skips the very first callback after install so a script (re)load
/// never fires a spurious pulse for "no screen -> current screen".
///
/// This exists because the overlay's own ambient poll (Python, XWayland
/// XQueryPointer / QCursor.pos()) returns a stale cached position on KDE
/// Wayland whenever no XWayland window is focused - true almost all the
/// time outside of an open radial menu, confirmed live on a real session
/// (two successive queries returned the identical stale point). KWin's own
/// `cursorPos`/`screenAt` are always live, so KDE gets this dedicated path
/// instead of the Python poll (see juhradial-overlay.py's monitor-switch
/// guard, which skips KDE Wayland for the same reason).
pub const KWIN_CURSOR_SCREEN_SCRIPT: &str = r#"
var lastScreen = null;
function reportScreenChange() {
    var out = workspace.screenAt(workspace.cursorPos);
    var name = out ? out.name : null;
    if (name !== null) {
        if (lastScreen !== null && name !== lastScreen) {
            callDBus("org.kde.juhradialmx", "/org/kde/juhradialmx/Daemon",
                     "org.kde.juhradialmx.Daemon", "TriggerHaptic", "monitor_switch");
        }
        lastScreen = name;
    }
}
workspace.cursorPosChanged.connect(reportScreenChange);
reportScreenChange();
"#;

/// Install the persistent cursor-screen KWin script (KDE only). Returns
/// whether installation succeeded, same as `window_tracker::install_kwin_script`.
pub fn watch_cursor_screen_kde() -> bool {
    crate::window_tracker::install_kwin_script(KWIN_CURSOR_SCREEN_SCRIPT, crate::window_tracker::KWIN_CURSOR_SCREEN_PLUGIN)
}

/// Menu diameter in pixels (matches overlay MENU_RADIUS * 2)
pub const MENU_DIAMETER: i32 = 300;

/// Minimum margin from screen edges in pixels
pub const EDGE_MARGIN: i32 = 20;

/// Menu radius (half of diameter)
pub const MENU_RADIUS: i32 = MENU_DIAMETER / 2;

/// Screen dimensions for edge clamping
#[derive(Debug, Clone, Copy)]
pub struct ScreenBounds {
    pub width: i32,
    pub height: i32,
}

impl Default for ScreenBounds {
    fn default() -> Self {
        // Default to common resolution, will be queried at runtime
        Self {
            width: 1920,
            height: 1080,
        }
    }
}

/// Cursor position with coordinates
#[derive(Debug, Clone, Copy, Default)]
pub struct CursorPosition {
    pub x: i32,
    pub y: i32,
}

impl CursorPosition {
    /// Create a new cursor position
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Apply edge clamping to ensure menu fits on screen
    ///
    /// Adjusts coordinates to maintain minimum margin from screen edges
    /// while keeping the full menu visible.
    ///
    /// # Arguments
    /// * `bounds` - Screen dimensions to clamp within
    ///
    /// # Returns
    /// New CursorPosition with clamped coordinates
    pub fn clamp_to_screen(&self, bounds: &ScreenBounds) -> Self {
        let min_x = EDGE_MARGIN + MENU_RADIUS;
        let max_x = bounds.width - EDGE_MARGIN - MENU_RADIUS;
        let min_y = EDGE_MARGIN + MENU_RADIUS;
        let max_y = bounds.height - EDGE_MARGIN - MENU_RADIUS;

        Self {
            x: self.x.clamp(min_x, max_x),
            y: self.y.clamp(min_y, max_y),
        }
    }
}

/// Get current cursor position
///
/// Attempts to query cursor position using available methods:
/// 1. Hyprland (wlroots-based Wayland) - via hyprctl
/// 2. KWin scripting (Wayland) - most accurate for Plasma 6 Wayland multi-monitor
/// 3. KWin D-Bus API (older Plasma versions)
/// 4. GNOME Shell extension D-Bus (GNOME Wayland)
/// 5. XWayland XQueryPointer (any Wayland compositor with XWayland)
/// 6. xdotool fallback (X11)
/// 7. Screen center fallback (ensures menu is always visible)
pub fn get_cursor_position() -> CursorPosition {
    // Try Hyprland first (wlroots-based Wayland compositor)
    if let Some(pos) = get_cursor_via_hyprland() {
        return pos;
    }

    // KWin scripting is handled by the input handlers through the shared
    // native zbus client, which calls ShowMenuAtCursor asynchronously. This
    // fallback path is only reached when that KWin path isn't used or fails.

    // Try KWin D-Bus property (older Plasma versions)
    if let Some(pos) = get_cursor_via_kwin_dbus() {
        return pos;
    }

    // Try GNOME Shell extension D-Bus (GNOME Wayland)
    if let Some(pos) = get_cursor_via_gnome_shell() {
        return pos;
    }

    // Try XWayland XQueryPointer (works on any compositor with XWayland)
    if let Some(pos) = get_cursor_via_xwayland() {
        return pos;
    }

    // Try xdotool (works on X11)
    if let Some(pos) = get_cursor_via_xdotool() {
        return pos;
    }

    // Fallback: use screen center so menu is always visible
    let bounds = get_screen_bounds();
    tracing::warn!(
        "Could not query cursor position, using screen center ({}, {})",
        bounds.width / 2,
        bounds.height / 2
    );
    CursorPosition::new(bounds.width / 2, bounds.height / 2)
}

/// `get_cursor_position` for the input handlers, run on the blocking pool.
///
/// The query starts helper programs and opens a connection to the X server:
/// under 10 ms on a quiet X11 session, but a reporter's journal has presses
/// with a pointer stall of 120 to 180 ms right behind it. Run on a runtime
/// worker, the query holds up everything that worker drives, and while the
/// worker that was waiting for input is busy no other worker takes that wait
/// over, so the forwarding of the grabbed mouse stops for as long as the
/// query runs (issue #210; the device scans in evdev.rs had the same
/// effect). The caller still waits for the answer, so a press and its
/// release keep their order.
pub async fn get_cursor_position_off_runtime() -> CursorPosition {
    query_off_runtime(get_cursor_position).await
}

async fn query_off_runtime<F>(query: F) -> CursorPosition
where
    F: FnOnce() -> CursorPosition + Send + 'static,
{
    match tokio::task::spawn_blocking(query).await {
        Ok(position) => position,
        Err(error) => {
            // A panic in the query, or a runtime that is shutting down.
            tracing::error!(%error, "Cursor query task failed");
            CursorPosition::new(0, 0)
        }
    }
}

/// Query cursor position via Hyprland (wlroots-based Wayland compositor)
///
/// Uses Hyprland IPC socket for fast cursor position retrieval.
/// Falls back to hyprctl subprocess if socket fails.
/// Only attempts if HYPRLAND_INSTANCE_SIGNATURE env var is set.
fn get_cursor_via_hyprland() -> Option<CursorPosition> {
    // Only try if we're actually running on Hyprland
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;

    // Try socket first (much faster than subprocess)
    if let Some(pos) = get_cursor_via_hyprland_socket(&sig) {
        return Some(pos);
    }

    // Fallback to subprocess
    let output = Command::new("hyprctl").arg("cursorpos").output().ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Output format: "x, y" (e.g., "2536, 1109")
    let parts: Vec<&str> = stdout.trim().split(',').collect();
    if parts.len() >= 2 {
        let x: i32 = parts[0].trim().parse().ok()?;
        let y: i32 = parts[1].trim().parse().ok()?;
        tracing::debug!(x, y, "Got cursor position via Hyprland (subprocess)");
        return Some(CursorPosition::new(x, y));
    }

    None
}

/// Query cursor position via Hyprland IPC socket (faster than subprocess)
fn get_cursor_via_hyprland_socket(sig: &str) -> Option<CursorPosition> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let xdg_runtime =
        std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/1000".to_string());
    let socket_path = format!("{}/hypr/{}/.socket.sock", xdg_runtime, sig);

    let mut stream = UnixStream::connect(&socket_path).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_millis(50)))
        .ok()?;

    stream.write_all(b"cursorpos").ok()?;

    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).ok()?;

    let response = String::from_utf8_lossy(&buf[..n]);
    let parts: Vec<&str> = response.trim().split(',').collect();

    if parts.len() >= 2 {
        let x: i32 = parts[0].trim().parse().ok()?;
        let y: i32 = parts[1].trim().parse().ok()?;
        tracing::debug!(x, y, "Got cursor position via Hyprland socket");
        return Some(CursorPosition::new(x, y));
    }

    None
}

/// Query cursor position via KWin D-Bus API (for Wayland)
fn get_cursor_via_kwin_dbus() -> Option<CursorPosition> {
    // Try various qdbus command names for different distros
    for cmd in &["qdbus-qt6", "qdbus6", "qdbus"] {
        // Try the cursorPos property (may not exist in all KWin versions)
        let output = Command::new(cmd)
            .args(["org.kde.KWin", "/KWin", "org.kde.KWin.cursorPos"])
            .output();

        if let Ok(output) = output {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // Output format: "x, y" (e.g., "960, 540")
                let parts: Vec<&str> = stdout.trim().split(',').collect();
                if parts.len() >= 2 {
                    let x: i32 = parts[0].trim().parse().ok()?;
                    let y: i32 = parts[1].trim().parse().ok()?;
                    tracing::debug!(x, y, "Got cursor position via KWin D-Bus");
                    return Some(CursorPosition::new(x, y));
                }
            }
        }
    }

    // KWin cursorPos is not available in Plasma 6
    // Fall through to other methods
    None
}

/// Query cursor position via GNOME Shell extension D-Bus
///
/// Uses the JuhRadial Cursor Helper GNOME Shell extension which exposes
/// `global.get_pointer()` over D-Bus. Only attempted when running on GNOME.
fn get_cursor_via_gnome_shell() -> Option<CursorPosition> {
    // Only try on GNOME desktops
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !desktop.to_uppercase().contains("GNOME") {
        return None;
    }

    let output = Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--dest=org.juhradial.CursorHelper",
            "/org/juhradial/CursorHelper",
            "org.juhradial.CursorHelper.GetCursorPosition",
        ])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Output format from dbus-send:
    //    int32 1234
    //    int32 567
    let mut x: Option<i32> = None;
    let mut y: Option<i32> = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("int32 ") {
            if x.is_none() {
                x = val.trim().parse().ok();
            } else {
                y = val.trim().parse().ok();
            }
        }
    }

    match (x, y) {
        (Some(x), Some(y)) => {
            tracing::debug!(x, y, "Got cursor position via GNOME Shell extension");
            Some(CursorPosition::new(x, y))
        }
        _ => None,
    }
}

/// Query cursor position via XWayland using XQueryPointer
///
/// Dynamically loads libX11.so.6 and calls XQueryPointer on the root window.
/// Works on any Wayland compositor with XWayland (COSMIC, GNOME, Sway, etc.).
/// Only attempted when DISPLAY env var is set.
fn get_cursor_via_xwayland() -> Option<CursorPosition> {
    // Only try if XWayland is running (DISPLAY is set)
    std::env::var("DISPLAY").ok()?;

    unsafe {
        let lib_name = std::ffi::CString::new("libX11.so.6").ok()?;
        let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return None;
        }

        // Resolve symbols
        let open_name = std::ffi::CString::new("XOpenDisplay").ok()?;
        let root_name = std::ffi::CString::new("XDefaultRootWindow").ok()?;
        let query_name = std::ffi::CString::new("XQueryPointer").ok()?;
        let close_name = std::ffi::CString::new("XCloseDisplay").ok()?;

        type XOpenDisplayFn = unsafe extern "C" fn(*const libc::c_char) -> *mut libc::c_void;
        type XDefaultRootWindowFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_ulong;
        type XQueryPointerFn = unsafe extern "C" fn(
            *mut libc::c_void,
            libc::c_ulong,
            *mut libc::c_ulong,
            *mut libc::c_ulong,
            *mut libc::c_int,
            *mut libc::c_int,
            *mut libc::c_int,
            *mut libc::c_int,
            *mut libc::c_uint,
        ) -> libc::c_int;
        type XCloseDisplayFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;

        // Resolve each symbol with null checks to avoid undefined behavior
        let open_ptr = libc::dlsym(lib, open_name.as_ptr());
        let root_ptr = libc::dlsym(lib, root_name.as_ptr());
        let query_ptr = libc::dlsym(lib, query_name.as_ptr());
        let close_ptr = libc::dlsym(lib, close_name.as_ptr());

        if open_ptr.is_null() || root_ptr.is_null() || query_ptr.is_null() || close_ptr.is_null() {
            libc::dlclose(lib);
            return None;
        }

        let x_open: XOpenDisplayFn = std::mem::transmute(open_ptr);
        let x_root: XDefaultRootWindowFn = std::mem::transmute(root_ptr);
        let x_query: XQueryPointerFn = std::mem::transmute(query_ptr);
        let x_close: XCloseDisplayFn = std::mem::transmute(close_ptr);

        let display = x_open(std::ptr::null());
        if display.is_null() {
            libc::dlclose(lib);
            return None;
        }

        let root = x_root(display);
        let mut root_return: libc::c_ulong = 0;
        let mut child_return: libc::c_ulong = 0;
        let mut root_x: libc::c_int = 0;
        let mut root_y: libc::c_int = 0;
        let mut win_x: libc::c_int = 0;
        let mut win_y: libc::c_int = 0;
        let mut mask: libc::c_uint = 0;

        let result = x_query(
            display,
            root,
            &mut root_return,
            &mut child_return,
            &mut root_x,
            &mut root_y,
            &mut win_x,
            &mut win_y,
            &mut mask,
        );

        x_close(display);
        libc::dlclose(lib);

        if result != 0 {
            tracing::debug!(
                x = root_x,
                y = root_y,
                "Got cursor position via XWayland XQueryPointer"
            );
            Some(CursorPosition::new(root_x, root_y))
        } else {
            None
        }
    }
}

/// Query cursor position via xdotool
fn get_cursor_via_xdotool() -> Option<CursorPosition> {
    let output = Command::new("xdotool")
        .args(["getmouselocation", "--shell"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut x: Option<i32> = None;
    let mut y: Option<i32> = None;

    for line in stdout.lines() {
        if let Some(val) = line.strip_prefix("X=") {
            x = val.parse().ok();
        } else if let Some(val) = line.strip_prefix("Y=") {
            y = val.parse().ok();
        }
    }

    match (x, y) {
        (Some(x), Some(y)) => Some(CursorPosition::new(x, y)),
        _ => None,
    }
}

/// Get screen bounds
///
/// Queries total screen dimensions across all monitors for edge clamping.
pub fn get_screen_bounds() -> ScreenBounds {
    // Try Hyprland first (wlroots-based Wayland compositor)
    if let Some(bounds) = get_screen_via_hyprland() {
        return bounds;
    }

    // Try xrandr (supports multi-monitor, works on X11 and XWayland)
    if let Some(bounds) = get_screen_via_xrandr() {
        return bounds;
    }

    // Fallback to xdotool (single monitor)
    if let Some(bounds) = get_screen_via_xdotool() {
        return bounds;
    }

    // Fallback to default
    tracing::warn!("Could not query screen bounds, using default 1920x1080");
    ScreenBounds::default()
}

/// Query screen bounds via Hyprland (wlroots-based Wayland compositor)
///
/// Uses `hyprctl monitors -j` to get monitor dimensions and calculates
/// the bounding box of all monitors.
fn get_screen_via_hyprland() -> Option<ScreenBounds> {
    // Only try hyprctl if we're actually running on Hyprland
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_err() {
        return None;
    }

    let output = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);

    // Parse JSON output to get monitor dimensions
    // Calculate bounding box of all monitors
    let monitors: Vec<serde_json::Value> = serde_json::from_str(&stdout).ok()?;

    let mut max_x = 0i32;
    let mut max_y = 0i32;

    for monitor in &monitors {
        // Use continue (not ?) so one bad monitor doesn't kill the whole query
        let x = match monitor.get("x").and_then(|v| v.as_i64()) {
            Some(v) => v as i32,
            None => continue,
        };
        let y = match monitor.get("y").and_then(|v| v.as_i64()) {
            Some(v) => v as i32,
            None => continue,
        };
        let width = match monitor.get("width").and_then(|v| v.as_i64()) {
            Some(v) => v as i32,
            None => continue,
        };
        let height = match monitor.get("height").and_then(|v| v.as_i64()) {
            Some(v) => v as i32,
            None => continue,
        };
        let scale = monitor.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);

        // Hyprland reports x/y in logical coords but width/height in physical pixels.
        // Divide by scale to get logical dimensions that match the cursor coordinate space.
        let logical_w = (width as f64 / scale) as i32;
        let logical_h = (height as f64 / scale) as i32;

        max_x = max_x.max(x + logical_w);
        max_y = max_y.max(y + logical_h);
    }

    if max_x > 0 && max_y > 0 {
        tracing::debug!(
            width = max_x,
            height = max_y,
            "Got screen bounds via Hyprland"
        );
        return Some(ScreenBounds {
            width: max_x,
            height: max_y,
        });
    }

    None
}

/// Query screen bounds via xrandr (for multi-monitor support)
fn get_screen_via_xrandr() -> Option<ScreenBounds> {
    let output = Command::new("xrandr").output().ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Look for "current WxH" in the first line
    // Example: "Screen 0: minimum 16 x 16, current 4480 x 1440, maximum 32767 x 32767"
    for line in stdout.lines() {
        if line.starts_with("Screen") && line.contains("current") {
            // Parse "current 4480 x 1440"
            if let Some(current_pos) = line.find("current") {
                let after_current = &line[current_pos + 8..];
                let parts: Vec<&str> = after_current
                    .split(',')
                    .next()?
                    .split_whitespace()
                    .collect();
                if parts.len() >= 3 && parts[1] == "x" {
                    let width = parts[0].parse().ok()?;
                    let height = parts[2].parse().ok()?;
                    tracing::debug!(width, height, "Got screen bounds via xrandr");
                    return Some(ScreenBounds { width, height });
                }
            }
        }
    }

    None
}

/// Query screen bounds via xdotool (fallback, single monitor only)
fn get_screen_via_xdotool() -> Option<ScreenBounds> {
    let output = Command::new("xdotool")
        .args(["getdisplaygeometry"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let parts: Vec<&str> = stdout.split_whitespace().collect();

    if parts.len() >= 2 {
        let width = parts[0].parse().ok()?;
        let height = parts[1].parse().ok()?;
        return Some(ScreenBounds { width, height });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cursor_position_new() {
        let pos = CursorPosition::new(100, 200);
        assert_eq!(pos.x, 100);
        assert_eq!(pos.y, 200);
    }

    #[test]
    fn test_edge_clamping_center() {
        // Cursor in center of screen should not be clamped
        let bounds = ScreenBounds {
            width: 1920,
            height: 1080,
        };
        let pos = CursorPosition::new(960, 540);
        let clamped = pos.clamp_to_screen(&bounds);

        assert_eq!(clamped.x, 960);
        assert_eq!(clamped.y, 540);
    }

    #[test]
    fn test_edge_clamping_top_left() {
        // Cursor at (0, 0) should be clamped to minimum valid position
        let bounds = ScreenBounds {
            width: 1920,
            height: 1080,
        };
        let pos = CursorPosition::new(0, 0);
        let clamped = pos.clamp_to_screen(&bounds);

        // min_x = EDGE_MARGIN + MENU_RADIUS = 20 + 150 = 170
        assert_eq!(clamped.x, EDGE_MARGIN + MENU_RADIUS);
        assert_eq!(clamped.y, EDGE_MARGIN + MENU_RADIUS);
    }

    #[test]
    fn test_edge_clamping_bottom_right() {
        // Cursor at bottom-right corner should be clamped
        let bounds = ScreenBounds {
            width: 1920,
            height: 1080,
        };
        let pos = CursorPosition::new(1920, 1080);
        let clamped = pos.clamp_to_screen(&bounds);

        // max_x = width - EDGE_MARGIN - MENU_RADIUS = 1920 - 20 - 150 = 1750
        // max_y = height - EDGE_MARGIN - MENU_RADIUS = 1080 - 20 - 150 = 910
        assert_eq!(clamped.x, 1920 - EDGE_MARGIN - MENU_RADIUS);
        assert_eq!(clamped.y, 1080 - EDGE_MARGIN - MENU_RADIUS);
    }

    #[test]
    fn test_edge_clamping_near_edge() {
        // Cursor 10px from left edge should be clamped
        let bounds = ScreenBounds {
            width: 1920,
            height: 1080,
        };
        let pos = CursorPosition::new(10, 540);
        let clamped = pos.clamp_to_screen(&bounds);

        assert_eq!(clamped.x, EDGE_MARGIN + MENU_RADIUS); // 170
        assert_eq!(clamped.y, 540); // Y unchanged
    }

    #[test]
    fn test_menu_constants() {
        assert_eq!(MENU_DIAMETER, 300);
        assert_eq!(EDGE_MARGIN, 20);
        assert_eq!(MENU_RADIUS, 150);
    }

    #[test]
    fn test_kwin_cursor_script_passes_cursor_unscaled() {
        // Fractional scaling fix (#25): KWin logical coords already match the
        // overlay's Qt point space, so the cursor is passed through unchanged.
        assert!(KWIN_CURSOR_SCRIPT.contains("Math.round(pos.x)"));
        assert!(KWIN_CURSOR_SCRIPT.contains("Math.round(pos.y)"));
        // Neither the multiply nor the divide dpr correction must return: both
        // overshot (down-right and up-left respectively) at non-100% scaling.
        assert!(!KWIN_CURSOR_SCRIPT.contains("* dpr"));
        assert!(!KWIN_CURSOR_SCRIPT.contains("/ dpr"));
        assert!(!KWIN_CURSOR_SCRIPT.contains("devicePixelRatio"));
    }

    #[test]
    fn test_kwin_cursor_screen_script_uses_live_kwin_signals() {
        // Must react to workspace's own cursor-tracking signal, not a poll -
        // that's the whole point of this script over the overlay's Python
        // ambient timer, which reads a stale XWayland cache on KDE Wayland.
        assert!(KWIN_CURSOR_SCREEN_SCRIPT.contains("workspace.cursorPosChanged.connect"));
        assert!(KWIN_CURSOR_SCREEN_SCRIPT.contains("workspace.screenAt(workspace.cursorPos)"));
    }

    #[test]
    fn test_kwin_cursor_screen_script_dedupes_before_calling_dbus() {
        // callDBus must be conditioned on lastScreen actually differing, so a
        // script (re)install or same-screen jitter doesn't spam TriggerHaptic.
        assert!(KWIN_CURSOR_SCREEN_SCRIPT.contains("lastScreen !== null"));
        assert!(KWIN_CURSOR_SCREEN_SCRIPT.contains("name !== lastScreen"));
    }

    #[test]
    fn test_kwin_cursor_screen_script_triggers_monitor_switch_haptic() {
        assert!(KWIN_CURSOR_SCREEN_SCRIPT.contains("\"TriggerHaptic\""));
        assert!(KWIN_CURSOR_SCREEN_SCRIPT.contains("\"monitor_switch\""));
    }

    #[test]
    fn test_screen_bounds_default() {
        let bounds = ScreenBounds::default();
        assert_eq!(bounds.width, 1920);
        assert_eq!(bounds.height, 1080);
    }

    // --- issue #210: the cursor query must not hold up a runtime worker ---

    #[tokio::test]
    async fn a_cursor_query_does_not_run_on_the_runtime() {
        let runtime_thread = std::thread::current().id();
        let (ran_on, report) = std::sync::mpsc::channel();
        let position = query_off_runtime(move || {
            ran_on.send(std::thread::current().id()).unwrap();
            CursorPosition::new(7, 9)
        })
        .await;
        assert_eq!((position.x, position.y), (7, 9));
        assert_ne!(report.recv().unwrap(), runtime_thread);
    }

    /// What the pointer felt: a task that has something to do every few
    /// milliseconds (the forwarding of the grabbed mouse) gets its turns
    /// while a slow query is under way. Counted, not timed: on this
    /// one-thread runtime a query that blocks it leaves the task no turn at
    /// all, and a slow machine only makes the count smaller.
    #[tokio::test]
    async fn a_slow_cursor_query_does_not_hold_up_other_tasks() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        let turns = Arc::new(AtomicU32::new(0));
        let counted = turns.clone();
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(5)).await;
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        query_off_runtime(|| {
            std::thread::sleep(Duration::from_millis(300));
            CursorPosition::new(0, 0)
        })
        .await;
        let during = turns.load(Ordering::Relaxed);
        ticker.abort();
        assert!(during > 0, "another task had no turn while the query ran");
    }
}
