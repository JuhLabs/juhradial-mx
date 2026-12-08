#!/usr/bin/env python3
"""
JuhRadial MX - PyQt6 Radial Menu Overlay

Listens for MenuRequested signal and shows radial menu at cursor position.
Coordinates come from daemon via KWin scripting (accurate on multi-monitor Wayland).
Uses XWayland platform for window positioning (Wayland doesn't allow app-controlled positioning).

SPDX-License-Identifier: GPL-3.0
"""

from config_paths import CONFIG_DIR, CONFIG_FILE, PROFILES_FILE

import os
import sys
import ctypes
import ctypes.util

# Set process name to "juhradial-overlay" so it shows properly in system monitors
# instead of "python3". Uses prctl(PR_SET_NAME) on Linux.
try:
    ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True).prctl(
        15, b"juhradial-overlay", 0, 0, 0)  # PR_SET_NAME = 15
except (OSError, AttributeError):
    pass  # prctl unavailable on this platform

# Force XWayland platform - required for window positioning on Wayland
# (Native Wayland doesn't allow apps to position their own windows)


def _wait_for_x11(timeout=12.0):
    """Block until the X server behind $DISPLAY accepts connections.

    On a cold boot the autostart entry can outrun XWayland: DISPLAY is
    already exported by the session, but the socket is not accepting yet,
    so Qt's xcb platform aborts inside QApplication (issue #60: KDE crash
    notification, overlay dead until manually restarted). Waiting here
    costs nothing once the session is up (first connect succeeds).
    """
    import socket
    import time

    display = os.environ.get("DISPLAY", "")
    if not display.startswith(":"):
        return False  # No local X display to wait for.
    try:
        num = int(display[1:].split(".")[0])
    except ValueError:
        return False
    path = f"/tmp/.X11-unix/X{num}"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(1.0)
        try:
            s.connect(path)
            return True
        except OSError:
            time.sleep(0.25)
        finally:
            s.close()
    return False


from overlay_layer_shell import start_niri_layer_shell

_LAYER_SHELL = start_niri_layer_shell()
if _LAYER_SHELL is None:
    _wait_for_x11()
# "xcb;wayland": Qt treats this as an ordered fallback list. If XWayland
# still is not up (or is missing entirely), the overlay comes up on the
# native wayland platform - positioning degrades but nothing crashes.
os.environ["QT_QPA_PLATFORM"] = "xcb;wayland"
if _LAYER_SHELL is not None:
    os.environ["QT_QPA_PLATFORM"] = "wayland;offscreen"

import math
import shlex
import subprocess
from pathlib import Path

from PyQt6.QtWidgets import QApplication, QWidget, QSystemTrayIcon, QMenu
from PyQt6.QtCore import (
    Qt,
    QObject,
    pyqtSlot,
    QPropertyAnimation,
    QEasingCurve,
    QTimer,
    QFileSystemWatcher,
)
from PyQt6.QtGui import (
    QCursor,
    QGuiApplication,
    QPainter,
    QBrush,
    QIcon,
    QPixmap,
    QRegion,
    QColor,
)
from PyQt6.QtDBus import (
    QDBusConnection,
    QDBusInterface,
    QDBusPendingCallWatcher,
    QDBusPendingReply,
)

from overlay_constants import (
    MENU_RADIUS,
    CENTER_ZONE_RADIUS,
    SHADOW_OFFSET,
    SUBMENU_EXTEND,
    SUBMENU_ITEM_SPREAD_DEG,
    compute_ring_scale,
    map_and_clamp_menu,
    hover_gate,
    IS_HYPRLAND,
    IS_GNOME,
    IS_COSMIC,
    IS_KDE,
    IS_NIRI,
    IS_X11,
    _HAS_XWAYLAND,
    _log,
)
from overlay_tray import TrayStatus
from overlay_cursor import (
    _refresh_monitors,
    get_monitor_at_cursor,
    get_all_monitors_logical,
    get_cursor_position_hyprland,
    get_cursor_position_gnome,
    get_cursor_position_qt,
    get_cursor_position_for_move,
    get_cursor_position_live,
    get_cursor_position_xwayland,
    get_cursor_position_xwayland_synced,
    get_cursor_pos,
    get_kde_monitors_logical,
    find_monitor_at,
    get_current_monitor_name,
)
import overlay_actions
from overlay_media import MediaStateQuery, actions_use_media_state
from overlay_painting import RadialMenuPaintingMixin
import overlay_blur
from i18n import _


class RadialMenu(RadialMenuPaintingMixin, QWidget):
    # Tap threshold in milliseconds - below this is considered a "tap" (toggle mode)
    TAP_THRESHOLD_MS = 250

    def __init__(self):
        super().__init__()
        # Window flags depend on compositor:
        # - GNOME: Popup gets auto-dismissed when focus shifts. Use Tool instead.
        # - KDE/Hyprland/others: Popup works fine and receives mouse input.
        # - Native wayland platform (xcb fallback engaged): a parentless
        #   grabbing Popup is refused by qtwayland >= 6.9.1 ("Failed to create
        #   grabbing popup...") and the menu never maps, so use the Tool set.
        on_native_wayland = QApplication.instance().platformName() == "wayland"
        if IS_GNOME or on_native_wayland:
            self.setWindowFlags(
                Qt.WindowType.FramelessWindowHint
                | Qt.WindowType.WindowStaysOnTopHint
                | Qt.WindowType.Tool
                | Qt.WindowType.BypassWindowManagerHint
            )
        else:
            self.setWindowFlags(
                Qt.WindowType.FramelessWindowHint
                | Qt.WindowType.WindowStaysOnTopHint
                | Qt.WindowType.Popup
                | Qt.WindowType.BypassWindowManagerHint
            )
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground)
        self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground)
        # Ring scale: geometry constants are logical (1440p base); the window
        # is sized per-monitor in _apply_ring_scale and painting scales up.
        self.ring_scale = 1.0
        self.win_px = self._get_win_px()
        self.setFixedSize(self.win_px, self.win_px)
        self.setMouseTracking(True)

        # Full-screen catcher shown behind the ring in toggle mode so a click
        # anywhere outside the ring dismisses the menu (issue #59, opt-out via
        # radial.click_outside_closes).
        self._scrim = _DismissScrim(lambda: self._close_menu(execute=False), self)

        # Pre-set circular mask on KDE so the very first frame is shaped
        if IS_KDE:
            half_win = self.win_px // 2
            r = half_win
            self.setMask(QRegion(
                half_win - r, half_win - r, r * 2, r * 2,
                QRegion.RegionType.Ellipse,
            ))
        self.setWindowTitle("JuhRadial MX")  # For window rule matching (Hyprland, etc.)

        self.highlighted_slice = -1
        self.menu_center_x = 0
        self.menu_center_y = 0
        self._hover_anchors = {}  # Per-source pointer offset the menu opened at
        self._hover_armed = set()  # Sources whose pointer has deliberately moved
        self._paint_suppressed = False  # Suppress painting during COSMIC sync

        # Sub-menu state
        self.submenu_active = False  # True when showing a submenu
        self.submenu_slice = -1  # Which main slice has active submenu
        self.highlighted_subitem = -1  # Which sub-item is highlighted (-1 = none)

        # Animation state - per-slice highlight progress (0.0 = off, 1.0 = full)
        self.slice_highlights = [0.0] * 8
        # Submenu pop-out animation progress (0.0 = hidden, 1.0 = fully shown)
        self.submenu_progress = 0.0
        # Selection flash (slice index to flash, -1 = none)
        self.flash_slice = -1
        self.flash_progress = 0.0  # 1.0 = bright, fades to 0.0
        # Menu open bloom scale (0.0 = start, 1.0 = settled)
        self.bloom_progress = 0.0
        # Center zone pulse (0.0 = start, 1.0 = settled)
        self.center_pulse = 0.0

        # Toggle mode: True when menu was opened with a quick tap and stays open
        self.toggle_mode = False
        # Timestamp of the last close; used to debounce the daemon's duplicate
        # MenuRequested emission (see on_show).
        self._menu_closed_at = 0.0
        # Track when menu was shown (for tap detection)
        self.show_time = None

        # D-Bus setup. Subscribe with an EMPTY service name: QtDBus resolves
        # a named service to its unique bus name when the match rule is
        # installed, so a daemon restart (or a name-ownership race at startup)
        # leaves the subscription bound to a stale sender and the overlay
        # goes deaf to MenuRequested. Path + interface still scope the match.
        bus = QDBusConnection.sessionBus()
        ok_show = bus.connect(
            "",
            "/org/kde/juhradialmx/Daemon",
            "org.kde.juhradialmx.Daemon",
            "MenuRequested",
            "ii",
            self.on_show,
        )
        # Listen for HideMenu without parameters - we track duration ourselves
        ok_hide = bus.connect(
            "",
            "/org/kde/juhradialmx/Daemon",
            "org.kde.juhradialmx.Daemon",
            "HideMenu",
            "",
            self.on_hide,
        )
        ok_cursor = bus.connect(
            "",
            "/org/kde/juhradialmx/Daemon",
            "org.kde.juhradialmx.Daemon",
            "CursorMoved",
            "ii",
            self.on_cursor_moved,
        )
        print(
            f"[DBUS] signal subscriptions: MenuRequested={ok_show} "
            f"HideMenu={ok_hide} CursorMoved={ok_cursor}",
            flush=True,
        )
        # Prime the KScreen layout cache off the latency-critical open path.
        if IS_KDE and not IS_X11 and _HAS_XWAYLAND:
            _log(f"KScreen layout primed: {get_kde_monitors_logical()}")

        # Listen for language changes from settings process
        bus.connect(
            "",  # any sender
            "/org/kde/juhradialmx/Settings",
            "org.kde.juhradialmx.Settings",
            "LanguageChanged",
            "s",
            self._on_language_changed,
        )

        # D-Bus interface for calling daemon methods (haptic feedback)
        self.daemon_iface = QDBusInterface(
            "org.kde.juhradialmx",
            "/org/kde/juhradialmx/Daemon",
            "org.kde.juhradialmx.Daemon",
            bus,
        )
        self._haptic_watchers = set()
        self._pending_haptic_events = set()
        self._media_state_query = MediaStateQuery(parent=self)
        self._media_state_query.state_changed.connect(self._on_media_state_changed)
        print(
            f"[DBUS] D-Bus interface created - isValid: {self.daemon_iface.isValid()}"
        )

        # Fade animation
        self.anim = QPropertyAnimation(self, b"windowOpacity")
        self.anim.setDuration(180)
        self.anim.setEasingCurve(QEasingCurve.Type.OutCubic)

        # Cursor polling timer for toggle mode (tracks cursor position when menu stays open)
        self.cursor_timer = QTimer(self)
        self.cursor_timer.timeout.connect(self._poll_cursor)
        self.cursor_timer.setInterval(16)  # ~60fps

        # Animation timer - runs while menu is visible for smooth transitions
        self._anim_timer = QTimer(self)
        self._anim_timer.timeout.connect(self._tick_animations)
        self._anim_timer.setInterval(16)  # ~60fps

        # Ambient monitor-switch watcher - unlike cursor_timer/_anim_timer,
        # this runs for the process's whole lifetime, not just while the
        # menu is open, since a monitor crossing can happen at any time.
        #
        # Skipped on all of KDE (X11 and Wayland alike): the daemon always
        # installs cursor::KWIN_CURSOR_SCREEN_SCRIPT there (detect_desktop()
        # only checks XDG_CURRENT_DESKTOP, not session type), a persistent
        # KWin script driven by workspace.cursorPosChanged/screenAt that
        # always sees the live position - running this poll too on KDE X11
        # would double-pulse every crossing. On KDE Wayland specifically the
        # poll would also be flat-out wrong on its own: XWayland only tracks
        # the cursor while it's over an XWayland window, so
        # get_cursor_position_xwayland()/QCursor.pos() return a stale, frozen
        # point the rest of the time - confirmed live (two successive queries
        # returned the identical stale coordinate).
        self._last_monitor_name = None
        if not IS_KDE:
            self._monitor_watch_timer = QTimer(self)
            self._monitor_watch_timer.timeout.connect(self._check_monitor_switch)
            self._monitor_watch_timer.start(400)  # kscreen-doctor lookups are 10s-cached

        print("=" * 60, flush=True)
        print("  JuhRadial MX - PyQt6 Overlay", flush=True)
        print("=" * 60, flush=True)
        print("\n  Modes:", flush=True)
        print("    Hold + release: Execute action on release", flush=True)
        print(
            f"    Quick tap (<{self.TAP_THRESHOLD_MS}ms): Menu stays open, click to select",
            flush=True,
        )
        print("\n  Actions (clockwise from top):", flush=True)
        directions = [
            "Top",
            "Top-Right",
            "Right",
            "Bottom-Right",
            "Bottom",
            "Bottom-Left",
            "Left",
            "Top-Left",
        ]
        for i, action in enumerate(overlay_actions.ACTIONS):
            print(f"    {directions[i]:12} -> {action[0]}", flush=True)
        print("\n" + "=" * 60 + "\n", flush=True)

    @pyqtSlot(str)
    def _on_language_changed(self, lang):
        """Reload translations immediately when settings changes language."""
        print(f"OVERLAY: Language changed to '{lang}' - reloading translations")
        from i18n import setup_i18n

        global _
        _ = setup_i18n()
        overlay_actions._ = _
        overlay_actions.ACTIONS = overlay_actions.load_actions_from_config()

    @pyqtSlot(int, int)
    def on_show(self, x, y):
        import time

        # The daemon emits MenuRequested twice per gesture press (~130us apart:
        # once from the hidraw handler, once from the gesture-event loop).
        # Debounce the duplicate in both directions: right after a close it
        # would reopen the menu the toggle-close branch just closed (so a second
        # tap never closes), and right after a fresh open it would re-run the
        # full cursor sync + show. 30ms is orders of magnitude above the
        # duplicate spacing but well under real inter-press gaps (fastest
        # observed on-device: ~117ms), so a fast second-tap-close or a rapid
        # re-open is never swallowed.
        now = time.time()
        if now - getattr(self, "_menu_closed_at", 0.0) < 0.03:
            print("OVERLAY: duplicate MenuRequested after close - ignored")
            return
        if (
            self.isVisible()
            and getattr(self, "show_time", None)
            and now - self.show_time < 0.03
        ):
            print("OVERLAY: duplicate MenuRequested while fresh - ignored")
            return

        # Reload translations for language changes
        from i18n import setup_i18n

        global _
        _ = setup_i18n()
        overlay_actions._ = _

        # Reload actions, theme, and translations from config each time menu is shown
        # This ensures changes from settings are picked up immediately
        overlay_actions.ACTIONS = overlay_actions.load_actions_from_config()
        overlay_actions.COLORS = overlay_actions.load_theme()
        overlay_actions.load_radial_image()
        overlay_actions.MINIMAL_MODE = overlay_actions.load_minimal_mode()
        overlay_actions.RING_OPACITY = overlay_actions.load_ring_opacity()
        overlay_actions.ICON_STYLE = overlay_actions.load_icon_style()

        # If already in toggle mode and menu is visible, this is a second tap to close
        if self.toggle_mode and self.isVisible():
            print("OVERLAY: Second tap detected - closing menu")
            self._close_menu(execute=False)
            self._menu_closed_at = now
            return

        # On Hyprland, re-query cursor position and monitor info for freshness
        # The D-Bus signal coordinates may be stale due to async timing
        if IS_HYPRLAND:
            _refresh_monitors()
            fresh_pos = get_cursor_position_hyprland()
            if fresh_pos:
                x, y = fresh_pos
                print(f"OVERLAY: Hyprland fresh cursor position: ({x}, {y})")

        # On GNOME Wayland, Mutter's XWayland only refreshes the X pointer
        # while the cursor is over an X11 surface, so on an all-Wayland
        # desktop QCursor.pos() returns a plausible-looking stale position.
        # Use the COSMIC/niri sync window purely to force that refresh, then
        # read the position through QCursor.pos(): it reflects the same
        # now-fresh XWayland pointer but in Qt logical space, which is what
        # self.move() expects (raw XQueryPointer pixels overshoot when Qt's
        # devicePixelRatio != 1, e.g. 4K at 200%). The raw sync reading is
        # kept as fallback, and the GNOME extension after that (Clutter
        # logical coords; may also differ from Qt space on HiDPI).
        if IS_GNOME:
            fresh_pos = None
            if not IS_X11 and _HAS_XWAYLAND:
                fresh_pos = get_cursor_position_xwayland_synced()
                if fresh_pos:
                    qt_pos = get_cursor_position_qt()
                    if qt_pos:
                        fresh_pos = qt_pos
                    x, y = fresh_pos
                    _log(f"GNOME sync: using position ({x}, {y})")
            if not fresh_pos:
                fresh_pos = get_cursor_position_qt()
                if fresh_pos:
                    x, y = fresh_pos
                    print(f"OVERLAY: GNOME QCursor position: ({x}, {y})")
                else:
                    fresh_pos = get_cursor_position_gnome()
                    if fresh_pos:
                        x, y = fresh_pos
                        print(f"OVERLAY: GNOME extension fallback: ({x}, {y})")

        # On KDE X11, use QCursor.pos() - it's in Qt's own coordinate space.
        if IS_KDE and IS_X11:
            from PyQt6.QtGui import QCursor
            qpos = QCursor.pos()
            x, y = qpos.x(), qpos.y()
            _log(f"KDE X11: QCursor position ({x}, {y})")

        # On KDE Wayland, trust the daemon/KWin coordinate. QCursor.pos()
        # comes from XWayland and can return a valid-looking stale position
        # when the pointer is not over an XWayland surface, especially after
        # Plasma scale changes. The daemon's KWin script converts the live
        # KWin logical cursor into the XWayland space used by self.move().
        elif IS_KDE and _HAS_XWAYLAND:
            _log(f"KDE Wayland: daemon/KWin cursor coords ({x},{y})")

        # On COSMIC, XWayland doesn't track the cursor unless it's over an
        # XWayland window.  Use a dedicated raw X11 sync window (truly
        # transparent ARGB, override-redirect) - no Qt overhead, no visual
        # artifacts.  The sync window is separate from the overlay.
        elif IS_COSMIC and _HAS_XWAYLAND:
            fresh_pos = get_cursor_position_xwayland_synced()
            if fresh_pos:
                x, y = fresh_pos
                _log(f"COSMIC sync: using position ({x}, {y})")

        # On niri, XWayland (via the integrated xwayland-satellite) only tracks
        # the cursor over an XWayland surface, and niri has no cursor IPC. The
        # menu is an override-redirect popup, which xwayland-satellite honors at
        # its requested coords, so use the same raw X11 sync path as COSMIC.
        elif IS_NIRI and _HAS_XWAYLAND:
            fresh_pos = get_cursor_position_xwayland_synced()
            if fresh_pos:
                x, y = fresh_pos
                _log(f"niri sync: using position ({x}, {y})")

        # Everything else with an X display: other Wayland compositors with
        # XWayland, and native X11 outside KDE and GNOME (Cinnamon, Xfce,
        # i3: _HAS_XWAYLAND only says DISPLAY is set). Re-query the pointer
        # in the space self.move() takes.
        elif not IS_HYPRLAND and not IS_GNOME and _HAS_XWAYLAND:
            fresh_pos = get_cursor_position_for_move()
            if fresh_pos:
                x, y = fresh_pos
                _log(f"X cursor position (Qt space): ({x}, {y})")

        # Detect which monitor the cursor is on and clamp menu to it.
        # Hyprland uses IPC monitor info (compositor-logical rect); KDE
        # Wayland uses the KScreen logical layout (the daemon's KWin cursor
        # is KWin-logical, which differs from Qt space per monitor under
        # mixed scaling - same disease as Hyprland issue #45); all others
        # use Qt screen geometry (accurate in XCB mode). On KScreen failure
        # fall through to the Qt scan so the menu keeps the old behaviour.
        kde_wayland = IS_KDE and not IS_X11 and _HAS_XWAYLAND
        kde_mons = get_kde_monitors_logical() if kde_wayland else []
        kde_mon = find_monitor_at(x, y, kde_mons) if kde_mons else None

        if IS_HYPRLAND:
            mon = get_monitor_at_cursor(x, y)
        else:
            mon = None
            from PyQt6.QtWidgets import QApplication
            app = QApplication.instance()
            if app:
                for screen in app.screens():
                    geo = screen.geometry()
                    if (geo.x() <= x < geo.x() + geo.width() and
                            geo.y() <= y < geo.y() + geo.height()):
                        mon = {
                            "x": geo.x(), "y": geo.y(),
                            "width": geo.width(), "height": geo.height(),
                            "name": screen.name(),
                        }
                        break
            if mon is None and app and app.screens():
                # Cursor outside all screens (e.g. rounding at edges) -
                # fall back to the primary screen
                geo = app.primaryScreen().geometry()
                mon = {
                    "x": geo.x(), "y": geo.y(),
                    "width": geo.width(), "height": geo.height(),
                    "name": app.primaryScreen().name(),
                }

        # On KDE Wayland the scan above ran with LOGICAL coords against Qt
        # rects, which can pick the wrong screen near a boundary. Override
        # with the Qt screen matching the logical monitor's connector so
        # ring scaling follows the screen the menu actually opens on.
        if kde_mon is not None:
            from PyQt6.QtWidgets import QApplication
            app = QApplication.instance()
            for screen in (app.screens() if app else []):
                if screen.name() == kde_mon.get("name"):
                    g = screen.geometry()
                    mon = {
                        "x": g.x(), "y": g.y(),
                        "width": g.width(), "height": g.height(),
                        "name": screen.name(),
                    }
                    break

        if mon:
            print(
                f"OVERLAY: Monitor: {mon['name']} ({mon['width']}x{mon['height']} at {mon['x']},{mon['y']})"
            )

        print(f"OVERLAY: MenuRequested at ({x}, {y})")
        _log(f"MenuRequested final pos: ({x}, {y})")

        # Size the ring for the monitor it opens on
        self._apply_ring_scale(mon)

        # Decide where the window goes. On Hyprland, hyprctl cursorpos is in
        # compositor-logical pixels while QWidget.move() is in Qt's own space;
        # under mixed/fractional scaling these differ, so we map the cursor's
        # fractional position onto the Qt screen and clamp the window in Qt space
        # (clamping before mapping overflows the edge on mixed scale, issue #45).
        # menu_center_x/y stay logical because the hover poll compares them
        # against get_cursor_pos() (also logical). Other compositors: logical
        # space already equals move() space, so clamp directly there.
        half = self.win_px // 2
        if IS_HYPRLAND and mon:
            from PyQt6.QtWidgets import QApplication
            app = QApplication.instance()
            qt_screens = []
            if app:
                for screen in app.screens():
                    g = screen.geometry()
                    qt_screens.append({
                        "x": g.x(), "y": g.y(),
                        "width": g.width(), "height": g.height(),
                        "name": screen.name(),
                    })
            placement = map_and_clamp_menu(
                x, y, mon, get_all_monitors_logical(), qt_screens, self.win_px
            )
            self.menu_center_x, self.menu_center_y = placement["logical_center"]
            move_x, move_y = placement["qt_origin"]
            _log(
                f"Hyprland placement: logical ({x},{y}) -> Qt {placement['qt_center']} "
                f"origin {placement['qt_origin']} logical_center {placement['logical_center']}; "
                f"qt_screens={[(s['name'], s['width'], s['height']) for s in qt_screens]}"
            )
        elif kde_wayland and kde_mon and kde_mons:
            # KDE Wayland: map the KWin-logical cursor onto the Qt screen by
            # fractional position (per connector name, bbox-affine fallback),
            # then clamp in Qt space - the identical machinery as Hyprland
            # issue #45, fed by KScreen. Reduces to identity when logical and
            # Qt rects match (100% scaling), so those setups are unaffected.
            # menu_center is the QT centre here: the hover poll compares it
            # against get_cursor_pos(), which reads QCursor.pos() (Qt space)
            # on KDE.
            from PyQt6.QtWidgets import QApplication
            app = QApplication.instance()
            qt_screens = []
            if app:
                for screen in app.screens():
                    g = screen.geometry()
                    qt_screens.append({
                        "x": g.x(), "y": g.y(),
                        "width": g.width(), "height": g.height(),
                        "name": screen.name(),
                    })
            placement = map_and_clamp_menu(
                x, y, kde_mon, kde_mons, qt_screens, self.win_px
            )
            self.menu_center_x, self.menu_center_y = placement["qt_center"]
            move_x, move_y = placement["qt_origin"]
            _log(
                f"KDE placement: logical ({x},{y}) -> Qt {placement['qt_center']} "
                f"origin {placement['qt_origin']}; kde_mon={kde_mon}"
            )
        else:
            if kde_wayland:
                _log("KDE placement: KScreen layout unavailable - identity fallback")
            if mon:
                x = max(mon["x"] + half, min(x, mon["x"] + mon["width"] - half))
                y = max(mon["y"] + half, min(y, mon["y"] + mon["height"] - half))
            self.menu_center_x = x
            self.menu_center_y = y
            move_x, move_y = x - half, y - half

        self.toggle_mode = False  # Reset toggle mode on new show
        self.show_time = time.time()  # Track when menu was shown

        # Reset submenu and animation state
        self.submenu_active = False
        self.submenu_slice = -1
        self.highlighted_subitem = -1
        self.slice_highlights = [0.0] * 8
        self.flash_slice = -1
        self.flash_progress = 0.0
        self.bloom_progress = 0.0
        self.center_pulse = 0.0

        # Position and show: set opacity to 0 and move BEFORE show to prevent
        # any visible frame at the wrong location on multi-monitor setups.
        # move_x/move_y were computed above (Qt space on Hyprland, logical space
        # otherwise).
        self.highlighted_slice = -1
        self._hover_anchors = {}
        self._hover_armed = set()
        self.setWindowOpacity(0.0)
        self.move(move_x, move_y)

        # On KDE Plasma, XWayland windows show a frozen wallpaper rectangle
        # behind transparent areas (KWin caches the wallpaper). The circular
        # mask removes the rectangular corners from the window. Set the mask
        # BEFORE show() so the first frame is already shaped. (A previous
        # per-frame 1px move() forced a recomposite but visibly shook the
        # centered wheel, especially on Nvidia, so it was removed.)
        if IS_KDE:
            self._update_kde_mask()
            self._apply_blur()

        self.show()
        self.raise_()
        self.activateWindow()
        if actions_use_media_state(overlay_actions.ACTIONS):
            QTimer.singleShot(0, self._refresh_media_glyph)

        # Animated-shader wallpapers leave a stale cached rectangle behind the
        # transparent window unless KWin is forced to recomposite (closed issue
        # #5). Do it ONCE, right after the window presents, with a single 1px
        # move-and-restore. This is NOT the removed per-frame nudge (issue #32
        # jitter): it fires exactly once per open, so the centered wheel is
        # steady. The circular mask above is preserved across the nudge.
        if IS_KDE:
            QTimer.singleShot(0, self._recompose_nudge)

        # Note: Cursor polling via QCursor.pos() doesn't work on Wayland while button is held
        # Instead, we use CursorMoved D-Bus signals from daemon which tracks evdev REL events
        # (cursor_timer is started in toggle mode after quick tap)

        self.anim.setStartValue(0.0)
        self.anim.setEndValue(1.0)
        self.anim.start()
        # Start animation timer for bloom + center pulse
        self._anim_timer.start()

        # Verify D-Bus interface is still valid (in case daemon restarted)
        if not self.daemon_iface.isValid():
            print("[DBUS] D-Bus interface invalid, recreating...")
            bus = QDBusConnection.sessionBus()
            self.daemon_iface = QDBusInterface(
                "org.kde.juhradialmx",
                "/org/kde/juhradialmx/Daemon",
                "org.kde.juhradialmx.Daemon",
                bus,
            )
            print(
                f"[DBUS] D-Bus interface recreated - isValid: {self.daemon_iface.isValid()}"
            )

        # Trigger haptic feedback for menu appearance
        self._trigger_haptic("menu_appear")

    def _get_center_radius(self):
        params = overlay_actions.RADIAL_PARAMS or {}
        return params.get("center_radius", params.get("ring_inner", CENTER_ZONE_RADIUS))

    def _get_outer_radius(self):
        params = overlay_actions.RADIAL_PARAMS or {}
        return params.get("ring_outer", MENU_RADIUS)

    def _get_submenu_extend(self):
        params = overlay_actions.RADIAL_PARAMS or {}
        return params.get("submenu_extend", SUBMENU_EXTEND)

    def _get_shadow_offset(self):
        params = overlay_actions.RADIAL_PARAMS or {}
        return params.get("shadow_offset", SHADOW_OFFSET)

    def _get_win_px(self, scale=1.0):
        """Effective window size (before monitor scale) for the current ring geometry.

        Always even: window-positioning code (four call sites) floors
        win_px // 2 for the cursor-centering offset, while painting/hit-testing
        use true division win_px / 2. An odd win_px would make those diverge
        by half a pixel, offsetting the drawn ring from where hover is tested.
        """
        half = (self._get_outer_radius() + self._get_shadow_offset() + self._get_submenu_extend()) * scale
        return int(round(half)) * 2

    def _get_submenu_item_radius(self):
        """Distance from center where submenu items sit (default: MENU_RADIUS + 45)."""
        return self._get_outer_radius() + self._get_submenu_extend() * (45 / SUBMENU_EXTEND)

    def _get_submenu_hit_radius(self):
        """Outer hit-test boundary for submenu hover (default: MENU_RADIUS + 60)."""
        return self._get_outer_radius() + self._get_submenu_extend() * (60 / SUBMENU_EXTEND)

    def _refresh_media_glyph(self):
        """Refresh the dynamic play/pause glyph without blocking menu input."""
        if self.isVisible() and actions_use_media_state(overlay_actions.ACTIONS):
            self._media_state_query.start()

    def _on_media_state_changed(self, playing):
        """Apply an asynchronous playerctl result to the dynamic media glyph."""
        overlay_actions.MEDIA_PLAYING = playing
        if self.isVisible():
            self.update()

    def _hover_gate(self, source, dx, dy):
        """Whether hover may highlight a slice yet.

        The window is clamped on-screen, so opening the menu near a monitor edge
        leaves the pointer well off the ring centre and the very first hover
        sample highlights a slice nobody aimed at (issue #60). Anchor on that
        first sample and arm only once the pointer moves clear of it, which also
        swallows the hand jitter of pressing the gesture button.
        """
        return hover_gate(self._hover_anchors, self._hover_armed, source, dx, dy)

    def _trigger_haptic(self, event):
        """Trigger haptic feedback without blocking the GUI thread.

        Args:
            event: One of "menu_appear", "slice_change", "confirm", "invalid"
        """
        print(
            f"[HAPTIC] _trigger_haptic called: event={event}, iface_valid={self.daemon_iface.isValid()}"
        )
        if self.daemon_iface.isValid():
            if event in self._pending_haptic_events:
                print(f"[HAPTIC] Coalescing pending {event} event")
                return

            pending_call = self.daemon_iface.asyncCall("TriggerHaptic", event)
            watcher = QDBusPendingCallWatcher(pending_call, self)
            self._pending_haptic_events.add(event)
            self._haptic_watchers.add(watcher)
            watcher.finished.connect(
                lambda finished_watcher, haptic_event=event: self._on_haptic_finished(
                    finished_watcher, haptic_event
                )
            )
        else:
            print(
                "[HAPTIC] ERROR: daemon_iface is INVALID - cannot send haptic signal"
            )

    def _on_haptic_finished(self, watcher, event):
        """Log an asynchronous haptic reply and release its watcher."""
        try:
            reply = QDBusPendingReply(watcher)
            if reply.isError():
                error = reply.error()
                print(
                    f"[HAPTIC] D-Bus call failed: {error.name()} - {error.message()}"
                )
            else:
                print(f"[HAPTIC] D-Bus call succeeded for {event}")
        finally:
            self._pending_haptic_events.discard(event)
            self._haptic_watchers.discard(watcher)
            watcher.deleteLater()

    def _check_monitor_switch(self):
        """Ambient tick: pulse when the cursor lands on a different monitor.

        Runs regardless of whether the radial menu is open - this is a
        background awareness cue, not part of the menu's own hover/select
        haptics.
        """
        pos = get_cursor_position_live()
        if not pos:
            from PyQt6.QtGui import QCursor
            qpos = QCursor.pos()
            pos = (qpos.x(), qpos.y())
        name = get_current_monitor_name(*pos)
        if name is None:
            return
        if self._last_monitor_name is not None and name != self._last_monitor_name:
            self._trigger_haptic("monitor_switch")
        self._last_monitor_name = name

    def _apply_ring_scale(self, mon):
        """Scale the ring window to the monitor it is shown on.

        Drawing stays in logical base coordinates (paintEvent applies
        QPainter.scale); hit-testing divides physical offsets by the factor.
        """
        scale = compute_ring_scale(mon.get("height") if mon else None)
        target_win_px = self._get_win_px(scale)
        if abs(scale - self.ring_scale) < 0.01 and target_win_px == self.win_px:
            return
        self.ring_scale = scale
        self.win_px = target_win_px
        self.setFixedSize(self.win_px, self.win_px)
        self._update_kde_mask()
        print(f"OVERLAY: Ring scale {scale:.2f} -> window {self.win_px}px")

    def _recompose_nudge(self):
        """One-shot 1px move-and-restore to force a single KWin recomposite.

        Fired once per menu open (via QTimer.singleShot after present) so an
        animated-shader wallpaper recomposites behind the transparent window and
        does not leave a stale cached rectangle (closed issue #5). Unlike the
        removed per-frame nudge (issue #32 jitter), this runs exactly once, and
        the restore is deferred one event-loop tick so KWin sees both positions.
        """
        if not IS_KDE:
            return
        pos = self.pos()
        self.move(pos.x() + 1, pos.y())
        QTimer.singleShot(0, lambda: self.move(pos.x(), pos.y()))

    def _apply_blur(self):
        """Frost what lies behind the ring disc (Settings > Menu background
        blur, KWin only). Re-applied on every open: the window size follows
        the monitor and the ring size can change between opens."""
        try:
            on = bool(overlay_actions._config_section("blur_enabled", True))
            rects = []
            # Minimal mode floats the icons without a disc: a frosted disc
            # behind them reads as a stray circle, so nothing is frosted.
            if on and not overlay_actions.MINIMAL_MODE:
                outer = (overlay_actions.RADIAL_PARAMS or {}).get("ring_outer", MENU_RADIUS - 6)
                rects = overlay_blur.ring_blur_rects(
                    self.win_px, outer * self.ring_scale, self.devicePixelRatioF())
            overlay_blur.set_blur_behind(self.winId(), rects)
        except Exception as e:  # never let a cosmetic effect break the menu
            print(f"OVERLAY: blur-behind skipped: {e}")

    def _update_kde_mask(self):
        """Set circular window mask on KDE to eliminate rectangular artifact."""
        if not IS_KDE:
            return
        half_win = self.win_px // 2
        # Use the full inscribed circle of the window. This clips the
        # rectangular corners (prevents KWin wallpaper cache artifact)
        # while being large enough to contain all rendered content
        # including hover glow, shadows, and submenu items.
        r = half_win
        self.setMask(QRegion(
            half_win - r, half_win - r, r * 2, r * 2,
            QRegion.RegionType.Ellipse,
        ))

    def _tick_animations(self):
        """Update animation state for smooth hover transitions."""
        dirty = False
        for i in range(8):
            target = 1.0 if i == self.highlighted_slice else 0.0
            current = self.slice_highlights[i]
            if current < target:
                self.slice_highlights[i] = min(1.0, current + 0.15)  # ~112ms in
                dirty = True
            elif current > target:
                self.slice_highlights[i] = max(0.0, current - 0.20)  # ~80ms out
                dirty = True

        # Submenu pop-out animation
        if self.submenu_active and self.submenu_progress < 1.0:
            self.submenu_progress = min(1.0, self.submenu_progress + 0.08)  # ~200ms
            dirty = True

        # Selection flash decay (~160ms so the confirm ripple reads)
        if self.flash_progress > 0:
            self.flash_progress = max(0.0, self.flash_progress - 0.10)
            dirty = True
            if self.flash_progress <= 0:
                self.flash_slice = -1

        # Menu open bloom (0 -> 1 over ~220ms)
        if self.bloom_progress < 1.0:
            self.bloom_progress = min(1.0, self.bloom_progress + 0.075)
            dirty = True

        # Center zone pulse (0 -> 1 over ~350ms)
        if self.center_pulse < 1.0:
            self.center_pulse = min(1.0, self.center_pulse + 0.05)
            dirty = True

        if dirty:
            self.update()
        elif self._anim_timer.isActive():
            # All animations settled - stop timer to save CPU. KDE uses a
            # shaped window mask for transparency artifacts; moving the window
            # every frame makes the centered radial wheel visibly shake.
            self._anim_timer.stop()

    @pyqtSlot()
    def on_hide(self):
        """Handle HideMenu signal - determine tap vs hold based on time elapsed."""
        import time

        # Guard: if menu was already closed (e.g., by toggle-close in on_show),
        # don't process another HideMenu - it would use stale show_time and
        # might execute an action on the already-hidden menu.
        if not self.isVisible():
            print("OVERLAY: HideMenu received but menu already hidden - ignoring")
            return

        # Calculate how long the menu was shown
        if self.show_time:
            duration_ms = (time.time() - self.show_time) * 1000
        else:
            duration_ms = 1000  # Default to hold mode if no time recorded

        print(f"OVERLAY: HideMenu received (duration={duration_ms:.0f}ms)")

        if duration_ms < self.TAP_THRESHOLD_MS:
            # Quick tap - enter toggle mode
            print("OVERLAY: Quick tap detected - entering toggle mode")
            self.toggle_mode = True
            # Start cursor polling for hover detection in toggle mode
            self.cursor_timer.start()
            # Menu stays open - user will click to select or tap again to close.
            # A full-screen scrim behind the ring makes a click anywhere
            # outside the ring dismiss it (issue #59).
            if self._click_outside_closes():
                self._scrim.cover_all()
                self._scrim.show()
                self._scrim.lower()   # keep below the ring window
                self.raise_()
        else:
            # Normal hold-and-release - close and execute
            self._close_menu(execute=True)

    @pyqtSlot(int, int)
    def on_cursor_moved(self, dx, dy):
        """Handle cursor movement from daemon (relative to menu center)."""
        # dx, dy are relative offsets from menu center (button press point),
        # in physical pixels, convert to the ring's logical space first.
        dx /= self.ring_scale
        dy /= self.ring_scale
        if not self._hover_gate("daemon", dx, dy):
            return
        distance = math.hypot(dx, dy)
        center_radius = self._get_center_radius()

        if distance < center_radius or distance > self._get_outer_radius():
            new_slice = -1
        else:
            # Calculate angle from relative position
            angle = math.degrees(math.atan2(dx, -dy))
            if angle < 0:
                angle += 360
            new_slice = int((angle + 22.5) / 45) % 8

        if new_slice != self.highlighted_slice:
            print(
                f"[HOVER-HOLD] on_cursor_moved: slice changed from {self.highlighted_slice} to {new_slice}"
            )
            # Trigger haptic for slice change (only when entering a valid slice)
            if new_slice >= 0:
                self._trigger_haptic("slice_change")
            self.highlighted_slice = new_slice
            # Start animation timer for smooth highlight transition
            if not self._anim_timer.isActive():
                self._anim_timer.start()
            self.update()

    def _reposition_cosmic(self):
        """Reposition overlay after XWayland syncs cursor position on COSMIC."""
        fresh_pos = get_cursor_position_xwayland()
        if fresh_pos:
            x, y = fresh_pos
            half = self.win_px // 2
            self.menu_center_x = x
            self.menu_center_y = y
            self.move(x - half, y - half)
            print(f"OVERLAY: COSMIC reposition to ({x}, {y})")

    @staticmethod
    def _click_outside_closes():
        """Whether a click outside the ring dismisses the open menu (issue #59).
        Defaults on; opt out with config radial.click_outside_closes = false."""
        return bool(overlay_actions._config_radial_section().get("click_outside_closes", True))

    def hideEvent(self, event):
        # Whatever path hides the ring, never leave the scrim up: an orphaned
        # scrim invisibly swallows every click on the desktop.
        if self._scrim is not None and self._scrim.isVisible():
            self._scrim.hide()
        super().hideEvent(event)

    def _close_menu(self, execute=True):
        import time
        # Record the close time so on_show can debounce the daemon's duplicate
        # MenuRequested on every close path, not just the toggle-close branch.
        self._menu_closed_at = time.time()
        self.cursor_timer.stop()
        if self._scrim is not None:
            self._scrim.hide()
        self.toggle_mode = False  # Reset toggle mode

        print(
            f"_close_menu: execute={execute}, submenu_active={self.submenu_active}, subitem={self.highlighted_subitem}, slice={self.highlighted_slice}"
        )

        if execute:
            if self.submenu_active and self.highlighted_subitem >= 0:
                # Execute submenu item
                submenu = overlay_actions.ACTIONS[self.submenu_slice][5]
                print(
                    f"_close_menu: Executing submenu item {self.highlighted_subitem} from slice {self.submenu_slice}"
                )
                if submenu and self.highlighted_subitem < len(submenu):
                    subitem = submenu[self.highlighted_subitem]
                    print(f"_close_menu: Subitem = {subitem}")
                    self._trigger_haptic("confirm")  # Haptic for selection confirm
                    self._execute_subaction(subitem)
            elif self.highlighted_slice >= 0:
                action = overlay_actions.ACTIONS[self.highlighted_slice]
                if action[1] == "submenu":
                    # Don't execute, show submenu instead (handled in toggle mode)
                    pass
                else:
                    # Trigger selection flash before closing
                    self.flash_slice = self.highlighted_slice
                    self.flash_progress = 1.0
                    self._anim_timer.start()
                    self.update()
                    self._trigger_haptic("confirm")  # Haptic for selection confirm
                    # Delay hide briefly so flash + confirm ripple are visible
                    QTimer.singleShot(110, lambda: self._finish_close(action))
                    return  # Don't hide yet

        # Reset submenu state and hide immediately (no flash)
        self._finish_hide()

    def _finish_close(self, action):
        """Complete the close after selection flash - execute action and hide."""
        self._execute_action(action)
        self._finish_hide()

    def _finish_hide(self):
        """Reset state and hide the menu."""
        # On KDE, make window invisible BEFORE stopping the animation timer.
        # Otherwise KWin gets one frame to show the cached wallpaper rectangle.
        if IS_KDE:
            self.setWindowOpacity(0.0)
        self._anim_timer.stop()
        self.submenu_active = False
        self.submenu_slice = -1
        self.highlighted_subitem = -1
        self.flash_slice = -1
        self.flash_progress = 0.0
        self.show_time = None  # Prevent stale duration in on_hide
        self.hide()
        if IS_KDE:
            self.clearMask()

    def _execute_action(self, action):
        label, cmd_type, cmd = action[0], action[1], action[2]
        print(f"Executing: {label}")

        try:
            if cmd_type == "exec":
                try:
                    cmd_args = (["juhradial-run-command", "--exec", cmd]
                                if os.environ.get("FLATPAK_ID") else shlex.split(cmd))
                    subprocess.Popen(
                        cmd_args, stdout=subprocess.DEVNULL,
                        stderr=(None if os.environ.get("FLATPAK_ID")
                                else subprocess.DEVNULL),
                    )
                except ValueError as e:
                    print(f"Invalid command syntax: {cmd} - {e}")
            elif cmd_type == "url":
                if cmd.startswith("-"):
                    print(f"Invalid URL (starts with -): {cmd}")
                else:
                    subprocess.Popen(
                        ["xdg-open", cmd],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
            elif cmd_type == "emoji":
                import shutil
                if os.environ.get("FLATPAK_ID"):
                    emoji_cmd = ["juhradial-run-command", "--emoji"]
                elif shutil.which("plasma-emojier"):
                    emoji_cmd = ["plasma-emojier"]
                elif shutil.which("gnome-characters"):
                    emoji_cmd = ["gnome-characters"]
                elif shutil.which("ibus"):
                    emoji_cmd = ["ibus", "emoji"]
                else:
                    emoji_cmd = ["xdg-open", "https://emojipedia.org"]
                subprocess.Popen(
                    emoji_cmd,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            elif cmd_type == "settings":
                overlay_actions.open_settings()
            elif cmd_type == "plugin":
                # "<folder>/<action id>"; the daemon reads the manifest and runs it.
                self.daemon_iface.asyncCall("RunPluginAction", cmd)
            elif cmd_type == "macro":
                # A saved macro, by id; the daemon plays it.
                self.daemon_iface.asyncCall("ExecuteMacro", cmd)
            elif cmd_type == "shortcut":
                # Key chords go through the daemon, which has the uinput
                # path native Wayland windows need (this branch was missing,
                # so Copy/Paste/Undo slices did nothing).
                self.daemon_iface.asyncCall("RunShortcut", cmd)
            elif cmd_type == "submenu":
                self.submenu_active = True
                self.submenu_slice = self.highlighted_slice
                self.highlighted_subitem = -1
                self.submenu_progress = 0.0
                self._update_kde_mask()
                if not self._anim_timer.isActive():
                    self._anim_timer.start()
                self.update()
                return  # Don't close menu
        except Exception as e:
            print(f"Error executing action: {e}")

    def _execute_subaction(self, subitem):
        """Execute a submenu item action."""
        label, cmd_type, cmd = subitem[0], subitem[1], subitem[2]
        print(f"Executing submenu: {label}")

        try:
            if cmd_type == "exec":
                try:
                    cmd_args = (["juhradial-run-command", "--exec", cmd]
                                if os.environ.get("FLATPAK_ID") else shlex.split(cmd))
                    subprocess.Popen(
                        cmd_args, stdout=subprocess.DEVNULL,
                        stderr=(None if os.environ.get("FLATPAK_ID")
                                else subprocess.DEVNULL),
                    )
                except ValueError as e:
                    print(f"Invalid command syntax: {cmd} - {e}")
            elif cmd_type == "url":
                if cmd.startswith("-"):
                    print(f"Invalid URL (starts with -): {cmd}")
                else:
                    subprocess.Popen(
                        ["xdg-open", cmd],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
            elif cmd_type == "easy_switch":
                try:
                    host_index = int(cmd)
                    if not 0 <= host_index <= 2:
                        print(
                            f"Easy-Switch: Invalid host index {host_index}, must be 0-2"
                        )
                        self._trigger_haptic("invalid")
                        return
                except ValueError:
                    print(f"Easy-Switch: Invalid host index format: {cmd}")
                    self._trigger_haptic("invalid")
                    return

                print(f"Easy-Switch: Switching to host {host_index}")
                try:
                    result = subprocess.run(
                        [
                            "gdbus",
                            "call",
                            "--session",
                            "--dest",
                            "org.kde.juhradialmx",
                            "--object-path",
                            "/org/kde/juhradialmx/Daemon",
                            "--method",
                            "org.kde.juhradialmx.Daemon.SetHost",
                            str(host_index),
                        ],
                        capture_output=True,
                        text=True,
                        timeout=5,
                    )
                    if result.returncode == 0:
                        print(
                            f"Easy-Switch: Successfully requested switch to host {host_index}"
                        )
                    else:
                        print(f"Easy-Switch D-Bus error: {result.stderr.strip()}")
                        self._trigger_haptic("invalid")
                except subprocess.TimeoutExpired:
                    print("Easy-Switch: D-Bus call timed out")
                    self._trigger_haptic("invalid")
                except Exception as e:
                    print(f"Easy-Switch D-Bus error: {e}")
                    self._trigger_haptic("invalid")
        except Exception as e:
            print(f"Error executing subaction: {e}")

    def _poll_cursor(self):
        """Poll cursor position for hover detection."""
        pos_x, pos_y = get_cursor_pos()
        cx = self.menu_center_x
        cy = self.menu_center_y

        # Physical offsets -> logical ring space
        dx = (pos_x - cx) / self.ring_scale
        dy = (pos_y - cy) / self.ring_scale
        if not self._hover_gate("poll", dx, dy):
            return
        distance = math.hypot(dx, dy)
        center_radius = self._get_center_radius()

        if (
            distance < center_radius or distance > self._get_submenu_hit_radius()
        ):
            new_slice = -1
        else:
            angle = math.degrees(math.atan2(dx, -dy))
            if angle < 0:
                angle += 360
            new_slice = int((angle + 22.5) / 45) % 8

        if self.submenu_active:
            subitem = self._get_subitem_at_position(dx, dy)
            if subitem >= 0:
                if subitem != self.highlighted_subitem:
                    self.highlighted_subitem = subitem
                    self._trigger_haptic("slice_change")
                    self.update()
                return
            if new_slice == self.submenu_slice or distance > self._get_outer_radius():
                if self.highlighted_subitem != -1:
                    self.highlighted_subitem = -1
                    self.update()
                return
            else:
                self.submenu_active = False
                self.submenu_slice = -1
                self.highlighted_subitem = -1
                self._update_kde_mask()

        if new_slice >= 0 and new_slice != self.highlighted_slice:
            action = overlay_actions.ACTIONS[new_slice]
            if action[1] == "submenu" and action[5]:
                self.submenu_active = True
                self.submenu_slice = new_slice
                self.highlighted_subitem = -1
                self.submenu_progress = 0.0
                self._update_kde_mask()
                if not self._anim_timer.isActive():
                    self._anim_timer.start()

        if new_slice != self.highlighted_slice:
            print(
                f"[HOVER-TOGGLE] _poll_cursor: slice changed from {self.highlighted_slice} to {new_slice}"
            )
            if new_slice >= 0:
                self._trigger_haptic("slice_change")
            self.highlighted_slice = new_slice
            if not self._anim_timer.isActive():
                self._anim_timer.start()
            self.update()

    def _get_subitem_at_position(self, dx, dy):
        """Check if cursor is over a submenu item. Returns item index or -1."""
        if not self.submenu_active or self.submenu_slice < 0:
            return -1

        submenu = overlay_actions.ACTIONS[self.submenu_slice][5]
        if not submenu:
            return -1

        parent_angle = self.submenu_slice * 45 - 90
        SUBMENU_RADIUS = self._get_submenu_item_radius()
        SUBITEM_SIZE = self._subitem_hit_radius()

        num_items = len(submenu)
        spread = SUBMENU_ITEM_SPREAD_DEG

        # Pick the NEAREST item within range rather than the first one scanned:
        # the hit radius can exceed half the spacing on a tightly packed fan, and
        # first-match would then hand overlapping area to the lower index.
        best_index = -1
        best_distance = None
        for i, item in enumerate(submenu):
            offset = (i - (num_items - 1) / 2) * spread
            item_angle = math.radians(parent_angle + offset)
            item_x = SUBMENU_RADIUS * math.cos(item_angle)
            item_y = SUBMENU_RADIUS * math.sin(item_angle)

            dist_to_item = math.hypot(dx - item_x, dy - item_y)
            if dist_to_item < SUBITEM_SIZE and (
                best_distance is None or dist_to_item < best_distance
            ):
                best_index = i
                best_distance = dist_to_item

        return best_index

    def mouseMoveEvent(self, event):
        # In toggle mode, _poll_cursor handles hover exclusively to avoid
        # oscillation between PyQt6 event coords and absolute screen coords.
        if self.toggle_mode:
            return
        cx = self.win_px / 2
        cy = self.win_px / 2
        pos = event.position()
        # Physical window coords -> logical ring space
        dx = (pos.x() - cx) / self.ring_scale
        dy = (pos.y() - cy) / self.ring_scale
        if not self._hover_gate("mouse", dx, dy):
            return
        distance = math.hypot(dx, dy)
        center_radius = self._get_center_radius()

        if distance < center_radius or distance > self._get_submenu_hit_radius():
            new_slice = -1
        else:
            angle = math.degrees(math.atan2(dx, -dy))
            if angle < 0:
                angle += 360
            new_slice = int((angle + 22.5) / 45) % 8

        if self.submenu_active:
            subitem = self._get_subitem_at_position(dx, dy)
            if subitem >= 0:
                if subitem != self.highlighted_subitem:
                    self.highlighted_subitem = subitem
                    self._trigger_haptic("slice_change")
                    self.update()
                return
            if new_slice == self.submenu_slice or distance > self._get_outer_radius():
                if self.highlighted_subitem != -1:
                    self.highlighted_subitem = -1
                    self.update()
                return
            else:
                self.submenu_active = False
                self.submenu_slice = -1
                self.highlighted_subitem = -1
                self._update_kde_mask()

        if new_slice >= 0 and new_slice != self.highlighted_slice:
            action = overlay_actions.ACTIONS[new_slice]
            if action[1] == "submenu" and action[5]:
                self.submenu_active = True
                self.submenu_slice = new_slice
                self.highlighted_subitem = -1
                self.submenu_progress = 0.0
                self._update_kde_mask()
                if not self._anim_timer.isActive():
                    self._anim_timer.start()

        if new_slice != self.highlighted_slice:
            print(
                f"[HOVER-MOUSE] mouseMoveEvent: slice changed from {self.highlighted_slice} to {new_slice}"
            )
            if new_slice >= 0:
                self._trigger_haptic("slice_change")
            self.highlighted_slice = new_slice
            if not self._anim_timer.isActive():
                self._anim_timer.start()
            self.update()

    def mousePressEvent(self, event):
        """Handle mouse press - used in toggle mode for selection."""
        if self.toggle_mode:
            if event.button() == Qt.MouseButton.LeftButton:
                print(
                    f"OVERLAY: Left click in toggle mode - slice={self.highlighted_slice}, submenu_active={self.submenu_active}, subitem={self.highlighted_subitem}"
                )
                self._close_menu(execute=True)
            elif event.button() == Qt.MouseButton.RightButton:
                print("OVERLAY: Right click in toggle mode - closing")
                self._close_menu(execute=False)
            # Ignore BackButton/ForwardButton (gesture button) - handled via D-Bus
            # Prevents race: Qt mouse event arrives before D-Bus ShowMenu signal,
            # which would close the menu then immediately reopen it.

    def mouseReleaseEvent(self, event):
        """Handle mouse release - only used in non-toggle mode."""
        pass

    def keyPressEvent(self, event):
        if event.key() == Qt.Key.Key_Escape:
            self._close_menu(execute=False)


class _DismissScrim(QWidget):
    """Transparent full-desktop catcher placed behind the ring while the menu is
    open in toggle mode. A click anywhere on it (outside the ring window)
    dismisses the menu without executing an action (issue #59). It paints a
    1/255-alpha fill (imperceptible) rather than nothing: on KDE, KWin shows a
    frozen cached-wallpaper sheet behind fully unpainted areas of XWayland
    windows (the artifact the ring's circular mask exists for), so the scrim
    must present real pixels. It only swallows the dismiss click; the ring
    stays on top and receives slice clicks."""

    def __init__(self, on_dismiss, ring):
        super().__init__()
        self._on_dismiss = on_dismiss
        self._ring = ring
        # BypassWindowManagerHint keeps the scrim in the same override-redirect
        # stacking layer as the ring, so lower()/raise_() order is honoured.
        self.setWindowFlags(
            Qt.WindowType.FramelessWindowHint
            | Qt.WindowType.WindowStaysOnTopHint
            | Qt.WindowType.Tool
            | Qt.WindowType.WindowDoesNotAcceptFocus
            | Qt.WindowType.BypassWindowManagerHint
        )
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground)
        self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground)
        self.setAttribute(Qt.WidgetAttribute.WA_ShowWithoutActivating)
        self.setCursor(Qt.CursorShape.ArrowCursor)
        # Failsafe: a scrim that outlives the ring silently swallows every
        # desktop click. While visible, verify the ring is still up; if not,
        # hide ourselves no matter which code path closed the menu.
        self._watchdog = QTimer(self)
        self._watchdog.setInterval(400)
        self._watchdog.timeout.connect(self._check_ring)

    def _check_ring(self):
        if not self._ring.isVisible():
            self.hide()

    def paintEvent(self, event):
        painter = QPainter(self)
        painter.fillRect(self.rect(), QColor(0, 0, 0, 1))
        painter.end()

    def showEvent(self, event):
        self._watchdog.start()
        super().showEvent(event)

    def hideEvent(self, event):
        self._watchdog.stop()
        super().hideEvent(event)

    def cover_all(self):
        """Resize to span every screen (Qt/XWayland space)."""
        from PyQt6.QtGui import QGuiApplication
        rect = None
        for screen in QGuiApplication.screens():
            g = screen.geometry()
            rect = g if rect is None else rect.united(g)
        if rect is not None:
            self.setGeometry(rect)

    def mousePressEvent(self, event):
        # Hide FIRST so the scrim can never survive its own dismiss click,
        # even if the dismiss callback raises.
        self.hide()
        self._on_dismiss()


def tray_icon_wanted():
    """Settings > Startup > Show tray icon (app.show_tray_icon, default on).
    Hidden, the app stays reachable from the launcher and the notifications
    (low battery) still arrive through notify-send."""
    import json
    try:
        cfg = json.loads((CONFIG_FILE).read_text())
        return bool((cfg.get("app") or {}).get("show_tray_icon", True))
    except (OSError, ValueError, AttributeError):
        return True


def follow_tray_setting(app, tray):
    """Show or hide the tray icon (and start or stop Flow) live when
    Settings changes them.

    Settings saves config.json atomically (temp file + rename), which drops a
    file watch, so watch the directory and re-read after a short debounce.
    """
    folder = str(CONFIG_DIR)
    watcher = QFileSystemWatcher([folder], app)
    debounce = QTimer(app)
    debounce.setSingleShot(True)
    debounce.setInterval(250)
    debounce.timeout.connect(lambda: tray.setVisible(tray_icon_wanted()))
    debounce.timeout.connect(follow_flow_setting)
    watcher.directoryChanged.connect(lambda _path: debounce.start())
    return watcher


def follow_flow_setting():
    """Start, stop or retune Flow when Settings saves config.json: the Flow
    server and its edge indicator live in this process. The flow package is
    imported only once Flow is on (it needs python-cryptography)."""
    import json
    try:
        cfg = json.loads((CONFIG_FILE).read_text())
        wanted = bool((cfg.get("flow") or {}).get("enabled", False))
    except (OSError, ValueError, AttributeError):
        return
    if not wanted and "flow" not in sys.modules:
        return
    try:
        from flow import apply_config
        apply_config()
    except Exception as e:
        _log(f"[Flow] Applying the settings failed: {e}")


def create_tray_icon(app, radial_menu):
    """Create system tray icon with menu"""
    icon = QIcon.fromTheme("juhradial-mx")

    icon_paths = [
        os.path.join(os.path.dirname(__file__), "..", "assets", "juhradial-mx.svg"),
        os.path.join("/usr/share/juhradial/assets", "juhradial-mx.svg"),
        os.path.join("/usr/share/icons/hicolor/scalable/apps", "juhradial-mx.svg"),
    ]

    if icon.isNull():
        for icon_path in icon_paths:
            if os.path.exists(icon_path):
                candidate = QIcon(icon_path)
                if not candidate.isNull():
                    icon = candidate
                    break

    if icon.isNull():
        pixmap = QPixmap(32, 32)
        pixmap.fill(Qt.GlobalColor.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing)
        painter.setBrush(QBrush(overlay_actions.COLORS["lavender"]))
        painter.setPen(Qt.PenStyle.NoPen)
        painter.drawEllipse(2, 2, 28, 28)
        painter.end()
        icon = QIcon(pixmap)

    tray = QSystemTrayIcon(icon, app)
    tray.setToolTip("JuhRadial MX")

    menu = QMenu()
    menu.setStyleSheet("""
        QMenu {
            background-color: #1e1e2e;
            color: #cdd6f4;
            border: 1px solid #45475a;
            border-radius: 8px;
            padding: 4px;
        }
        QMenu::item {
            padding: 8px 24px;
            border-radius: 4px;
        }
        QMenu::item:selected {
            background-color: #45475a;
        }
    """)

    settings_action = menu.addAction(_("Settings"))
    settings_action.triggered.connect(overlay_actions.open_settings)
    gaming_action = menu.addAction(_("Gaming mode"))

    menu.addSeparator()

    def exit_application():
        uid = str(os.getuid())
        for pattern in ("settings_dashboard.py", "settings-qt/main.py"):
            subprocess.run(["pkill", "-u", uid, "-f", pattern], capture_output=True)
        app.quit()

    exit_action = menu.addAction(_("Exit"))
    exit_action.triggered.connect(exit_application)

    tray.setContextMenu(menu)
    tray.setVisible(tray_icon_wanted())
    # Tooltip (device, battery, host, profile) and icon badge follow the daemon.
    tray.status = TrayStatus(tray, icon, parent=tray,
                             on_profile=lambda app: setattr(overlay_actions, "ACTIVE_APP", app),
                             on_hosts=overlay_actions.set_host_labels)
    tray.status.bind_gaming_action(gaming_action)

    return tray


class _OverlayBus(QObject):
    """org.kde.juhradialmx.overlay /Overlay: what Settings asks the ring
    process for (Flow lives here)."""

    # A slot that raises aborts the whole app under PyQt6: answer False instead.
    @pyqtSlot(result=bool)
    def SendCursor(self):
        try:
            from flow import get_handoff_manager
            manager = get_handoff_manager()
            if manager is None:
                return False
            screen = QGuiApplication.screenAt(QCursor.pos()) or QGuiApplication.primaryScreen()
            g = screen.geometry()
            manager.send_cursor({"x": g.x(), "y": g.y(), "width": g.width(), "height": g.height()})
            return True
        except Exception as e:
            print(f"OVERLAY: SendCursor failed: {e}")
            return False

    @pyqtSlot(str, str, result=bool)
    def IdentifyScreens(self, flow_monitor, flow_label):
        try:
            from overlay_identify import identify_screens
            return identify_screens(flow_monitor, flow_label)
        except Exception as e:
            print(f"OVERLAY: IdentifyScreens failed: {e}")
            return False


_overlay_bus = None


def _export_overlay_bus(bus):
    global _overlay_bus
    _overlay_bus = _OverlayBus()
    if not bus.registerObject("/Overlay", "org.kde.juhradialmx.Overlay", _overlay_bus,
                              QDBusConnection.RegisterOption.ExportAllSlots):
        print("OVERLAY: could not export /Overlay on D-Bus")


if __name__ == "__main__":
    app = QApplication(sys.argv)
    if _LAYER_SHELL is not None:
        # Qt has read "wayland;offscreen" for this process; apps started from
        # slices and Settings inherit the usual value, so a Qt app without the
        # wayland plugin still maps through XWayland instead of offscreen.
        os.environ["QT_QPA_PLATFORM"] = "xcb;wayland"
    app.setQuitOnLastWindowClosed(False)
    app.setApplicationName("JuhRadial MX")
    app.setDesktopFileName("juhradial-mx")

    from i18n import setup_i18n

    _ = setup_i18n()  # re-run now that QApplication exists, to set this app's text direction

    # Single-instance guard: a session-restored duplicate (issue #60) or a
    # double launch would both subscribe to MenuRequested and fight over
    # showing and grabbing the menu, breaking the gesture UX. Own a well-known
    # D-Bus name; if another overlay already holds it, exit fast before any
    # heavy loading. Mirrors the settings app (issue #65).
    bus = QDBusConnection.sessionBus()
    if not bus.isConnected():
        print(
            "session D-Bus unavailable - overlay cannot receive daemon signals, exiting",
            flush=True,
        )
        sys.exit(1)
    if not bus.registerService("org.kde.juhradialmx.overlay"):
        print(
            "another overlay instance owns org.kde.juhradialmx.overlay - exiting",
            flush=True,
        )
        sys.exit(0)

    _export_overlay_bus(bus)
    app.processEvents()

    # Load submenu icons and 3D radial image (requires QApplication)
    overlay_actions.load_ai_icons()
    app.processEvents()
    overlay_actions.load_os_icons()
    app.processEvents()
    overlay_actions.load_radial_image()
    app.processEvents()

    if _LAYER_SHELL is not None:
        from overlay_niri import create_niri_menu
        w = create_niri_menu(RadialMenu, _LAYER_SHELL)
        app.aboutToQuit.connect(_LAYER_SHELL.close)
    else:
        w = RadialMenu()
    app.processEvents()
    app.tray = create_tray_icon(app, w)
    app.tray_watch = follow_tray_setting(app, app.tray)

    # Start Flow server if enabled in config
    # NOTE: Cannot import settings_config here - it imports GTK4 (gi)
    # which deadlocks inside a PyQt6 process. Read JSON directly.
    try:
        import json as _json
        _cfg_path = str(CONFIG_FILE)
        with open(_cfg_path) as _f:
            _cfg = _json.load(_f)
        if _cfg.get("flow", {}).get("enabled", False):
            from flow import start_flow_server
            start_flow_server()
            _log("[Flow] Auto-started from config")
    except Exception as e:
        _log(f"[Flow] Auto-start failed: {e}")
        import traceback
        _log(traceback.format_exc())


    print("System tray icon active - right-click for menu", flush=True)
    ret = app.exec()
    sys.exit(ret)
