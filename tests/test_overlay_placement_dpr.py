#!/usr/bin/env python3
"""Regression tests for radial-menu placement under HiDPI / fractional scaling.

Covers issue #45 (Hyprland mixed-scale dual monitor: menu drifts further from
the cursor the further it is from the top-left) and guards against regressing
issue #25 (KDE Plasma Wayland / 100%, where identity placement is correct).

Root cause: hyprctl cursorpos is in compositor-logical pixels, while
QWidget.move() places windows in Qt's own coordinate space. With mixed/fractional
scaling those spaces differ (Qt may apply a devicePixelRatio, or XWayland scales
the surface), so passing logical coords straight to move() drifts the menu
proportionally to distance from the origin.

Fix: map the cursor's fractional position within its monitor onto the matching Qt
screen's geometry. That fraction is invariant across coordinate spaces, so the
menu lands on the cursor regardless of scale or which layer applies it.
"""

import sys

sys.path.insert(0, ".")

from overlay.overlay_constants import (
    map_logical_to_screen,
    hyprland_menu_center,
    map_and_clamp_menu,
)


def _geo(x, y, w, h, name=None):
    r = {"x": x, "y": y, "width": w, "height": h}
    if name is not None:
        r["name"] = name
    return r


def test_identity_when_geometries_match():
    # No scaling (100%, e.g. KDE Plasma Wayland per issue #25): the monitor's
    # logical geometry equals Qt's screen geometry, so mapping is a no-op.
    mon = {"x": 0, "y": 0, "width": 2560, "height": 1440, "name": "DP-1"}
    geo = _geo(0, 0, 2560, 1440)
    for lx, ly in [(0, 0), (930, 562), (1280, 720), (2559, 1439)]:
        assert map_logical_to_screen(lx, ly, mon, geo) == (lx, ly)


def test_issue45_primary_monitor_scaled_qt_space():
    # Issue #45: cursor at logical (930, 562) on HDMI-A-1 (logical 2560x1440),
    # but Qt reports that screen 1.6x smaller in its own space (2560/1.6=1600,
    # 1440/1.6=900). The menu center must follow the cursor's fraction onto Qt's
    # geometry, not sit at the raw logical coordinate.
    mon = {"x": 0, "y": 0, "width": 2560, "height": 1440, "name": "HDMI-A-1"}
    geo = _geo(0, 0, 1600, 900)
    cx, cy = map_logical_to_screen(930, 562, mon, geo)
    assert cx == round(930 / 2560 * 1600)  # 581
    assert cy == round(562 / 1440 * 900)   # 351


def test_second_monitor_offset_and_scaled():
    # eDP-2 sits to the right (logical 2560x1600 at scale 1.6 -> logical
    # 1600x1000 at logical origin 2560,0). Qt may place it at a different origin
    # and size in its own space; the fraction still maps correctly.
    mon = {"x": 2560, "y": 0, "width": 1600, "height": 1000, "name": "eDP-2"}
    geo = _geo(1600, 0, 1600, 1000)  # Qt origin differs from logical origin
    # cursor at the monitor's own centre -> Qt-space centre of that screen
    cx, cy = map_logical_to_screen(2560 + 800, 500, mon, geo)
    assert cx == 1600 + 800
    assert cy == 500


def test_corners_map_to_corners():
    mon = {"x": 0, "y": 0, "width": 2000, "height": 1000, "name": "X"}
    geo = _geo(100, 50, 1000, 500)
    assert map_logical_to_screen(0, 0, mon, geo) == (100, 50)
    assert map_logical_to_screen(2000, 1000, mon, geo) == (1100, 550)


def test_fraction_invariant_round_trip():
    # The core guarantee: whatever Qt-space geometry a monitor has, the cursor's
    # logical fraction maps to the same fraction of the Qt screen. Verified across
    # a spread of positions and arbitrary Qt scale ratios so the fix holds for any
    # monitor count / scale combination (1..N screens).
    mon = {"x": 1000, "y": 200, "width": 3840, "height": 2160, "name": "M"}
    for ratio in (1.0, 1.25, 1.5, 1.6, 2.0, 2.5):
        geo = _geo(0, 0, round(3840 / ratio), round(2160 / ratio))
        for fxi in range(0, 11):
            for fyi in range(0, 11):
                fx, fy = fxi / 10, fyi / 10
                lx = mon["x"] + fx * mon["width"]
                ly = mon["y"] + fy * mon["height"]
                cx, cy = map_logical_to_screen(lx, ly, mon, geo)
                # recovered fraction within the Qt screen matches the logical one
                rfx = (cx - geo["x"]) / geo["width"]
                rfy = (cy - geo["y"]) / geo["height"]
                assert abs(rfx - fx) < 0.01, f"ratio={ratio} fx={fx} rfx={rfx}"
                assert abs(rfy - fy) < 0.01, f"ratio={ratio} fy={fy} rfy={rfy}"


def test_degenerate_monitor_size_does_not_crash():
    # Defensive: a zero-sized monitor must not raise ZeroDivisionError.
    mon = {"x": 0, "y": 0, "width": 0, "height": 0, "name": "bad"}
    geo = _geo(0, 0, 1920, 1080)
    cx, cy = map_logical_to_screen(0, 0, mon, geo)
    assert isinstance(cx, int) and isinstance(cy, int)


# --- tiered orchestrator: hyprland_menu_center -----------------------------

# Issue #45 exact scenario: HDMI-A-1 scale 1.0 (logical 2560x1440) at 0,0 and
# eDP-2 scale 1.6 (logical 1600x1000) at 2560,0. Qt reports both screens 1.6x
# smaller in its own space (the overshoot factor seen in the report).
HYPR_MONS_45 = [
    {"x": 0, "y": 0, "width": 2560, "height": 1440, "name": "HDMI-A-1"},
    {"x": 2560, "y": 0, "width": 1600, "height": 1000, "name": "eDP-2"},
]
QT_SCREENS_45 = [
    _geo(0, 0, 1600, 900, "HDMI-A-1"),
    _geo(1600, 0, 1000, 625, "eDP-2"),
]


def test_orchestrator_name_match_issue45():
    # Cursor at logical (930, 562) on HDMI-A-1 -> mapped onto Qt's HDMI geometry.
    cursor_mon = HYPR_MONS_45[0]
    cx, cy = hyprland_menu_center(930, 562, cursor_mon, HYPR_MONS_45, QT_SCREENS_45)
    assert (cx, cy) == (round(930 / 2560 * 1600), round(562 / 1440 * 900))  # (581, 351)


def test_orchestrator_name_match_second_monitor():
    # Cursor on the fractional-scaled laptop screen maps onto its Qt geometry.
    cursor_mon = HYPR_MONS_45[1]
    lx, ly = 2560 + 800, 500  # centre of eDP-2 in logical space
    cx, cy = hyprland_menu_center(lx, ly, cursor_mon, HYPR_MONS_45, QT_SCREENS_45)
    # centre of eDP-2's Qt geometry (1600 + 1000/2, 625/2)
    assert (cx, cy) == (1600 + 500, round(625 / 2))


def test_orchestrator_falls_back_to_global_affine_when_names_differ():
    # XWayland may expose generic output names. With no name match, the global
    # affine over the desktop bounding box still removes the drift.
    qt_generic = [
        _geo(0, 0, 1600, 900, "XWAYLAND0"),
        _geo(1600, 0, 1000, 625, "XWAYLAND1"),
    ]
    cursor_mon = HYPR_MONS_45[0]
    cx, cy = hyprland_menu_center(930, 562, cursor_mon, HYPR_MONS_45, qt_generic)
    # logical desktop bbox: 0..4160 x 0..1440 ; qt bbox: 0..2600 x 0..900
    assert cx == round(930 / 4160 * 2600)
    assert cy == round(562 / 1440 * 900)


def test_orchestrator_identity_single_scale():
    # Single monitor at 100%: Qt geometry equals logical, mapping is a no-op.
    mons = [{"x": 0, "y": 0, "width": 2560, "height": 1440, "name": "DP-1"}]
    qt = [_geo(0, 0, 2560, 1440, "DP-1")]
    for lx, ly in [(0, 0), (930, 562), (2559, 1439)]:
        assert hyprland_menu_center(lx, ly, mons[0], mons, qt) == (lx, ly)


def test_orchestrator_identity_when_no_qt_screens():
    # No Qt screen info -> pass through unchanged (current behaviour preserved).
    mon = {"x": 0, "y": 0, "width": 2560, "height": 1440, "name": "DP-1"}
    assert hyprland_menu_center(930, 562, mon, [mon], []) == (930, 562)


def test_orchestrator_five_monitors_name_match():
    # Five monitors in a row, each mapped onto its own Qt geometry. Confirms the
    # fix scales to many displays.
    mons, qts = [], []
    lx0 = 0
    qx0 = 0
    for i in range(5):
        w = 1920
        mons.append({"x": lx0, "y": 0, "width": w, "height": 1080, "name": f"DP-{i}"})
        qts.append(_geo(qx0, 0, w // 2, 540, f"DP-{i}"))  # Qt 2x smaller
        lx0 += w
        qx0 += w // 2
    # cursor near right edge of the 4th monitor (index 3)
    lx = mons[3]["x"] + 1900
    cx, cy = hyprland_menu_center(lx, 500, mons[3], mons, qts)
    assert cx == qts[3]["x"] + round(1900 / 1920 * 960)
    assert cy == round(500 / 1080 * 540)


# --- map_and_clamp_menu: edge clamping in Qt space (issue #45 hardening) -----


def test_clamp_issue45_bottom_right_stays_inside_qt_screen():
    # The residual bug: logical 2560x1440 reported by Qt as 1600x900. A 484px
    # window at the bottom-right must stay fully inside the Qt screen. Clamping
    # in logical space with a Qt-space half left it ~90px off-screen.
    logical = _geo(0, 0, 2560, 1440, "HDMI-A-1")
    qt = _geo(0, 0, 1600, 900, "HDMI-A-1")
    p = map_and_clamp_menu(2559, 1439, logical, [logical], [qt], 484)
    assert p["qt_center"] == (1358, 658)
    ox, oy = p["qt_origin"]
    assert ox >= 0 and oy >= 0
    assert ox + 484 <= 1600 and oy + 484 <= 900


def test_clamp_top_left_corner_stays_inside():
    logical = _geo(0, 0, 2560, 1440, "HDMI-A-1")
    qt = _geo(0, 0, 1600, 900, "HDMI-A-1")
    p = map_and_clamp_menu(0, 0, logical, [logical], [qt], 484)
    ox, oy = p["qt_origin"]
    assert ox == 0 and oy == 0  # clamped to the corner, not negative


def test_clamp_negative_origin_monitor_preserved():
    # A monitor left of the origin keeps negative Qt coordinates.
    logical = _geo(-1920, 0, 1920, 1080, "DP-2")
    qt = _geo(-1536, 0, 1536, 864, "DP-2")
    p = map_and_clamp_menu(-960, 540, logical, [logical], [qt], 400)
    assert p["qt_center"] == (-768, 432)  # centre maps to centre


def test_clamp_identity_at_100_percent():
    logical = _geo(0, 0, 2560, 1440, "DP-1")
    qt = _geo(0, 0, 2560, 1440, "DP-1")
    p = map_and_clamp_menu(1280, 720, logical, [logical], [qt], 400)
    assert p["qt_center"] == (1280, 720)
    assert p["qt_origin"] == (1080, 520)
    assert p["logical_center"] == (1280, 720)


def test_clamp_interior_logical_center_round_trips():
    # Away from any edge, the logical center returned for hover must match the
    # original cursor (the back-derivation is the inverse of the mapping).
    logical = _geo(0, 0, 2560, 1440, "HDMI-A-1")
    qt = _geo(0, 0, 1600, 900, "HDMI-A-1")
    p = map_and_clamp_menu(930, 562, logical, [logical], [qt], 400)
    lx, ly = p["logical_center"]
    assert abs(lx - 930) <= 2 and abs(ly - 562) <= 2
    assert p["qt_center"] == (round(930 / 2560 * 1600), round(562 / 1440 * 900))


def test_clamp_identity_passthrough_without_qt_screens():
    # No Qt geometry: clamp in logical space against the cursor's monitor.
    mon = _geo(0, 0, 2560, 1440, "DP-1")
    p = map_and_clamp_menu(2559, 1439, mon, [mon], [], 400)
    assert p["qt_center"] == (2360, 1240)
    assert p["logical_center"] == (2360, 1240)


def test_clamp_global_affine_when_names_differ():
    # Generic XWayland output names -> global affine, still clamped on-screen.
    logical = [
        _geo(0, 0, 2560, 1440, "HDMI-A-1"),
        _geo(2560, 0, 1600, 1000, "eDP-2"),
    ]
    qt = [_geo(0, 0, 1600, 900, "XW0"), _geo(1600, 0, 1000, 625, "XW1")]
    p = map_and_clamp_menu(2560 + 1599, 999, logical[1], logical, qt, 400)
    ox, oy = p["qt_origin"]
    assert ox >= 0 and oy >= 0
    assert ox + 400 <= 2600 and oy + 400 <= 900  # qt desktop bbox is 2600x900


if __name__ == "__main__":
    import traceback

    failures = 0
    for name, fn in sorted(globals().items()):
        if name.startswith("test_") and callable(fn):
            try:
                fn()
                print(f"PASS {name}")
            except Exception:
                failures += 1
                print(f"FAIL {name}")
                traceback.print_exc()
    sys.exit(1 if failures else 0)


# --- issue #224: native X11 outside KDE and GNOME at devicePixelRatio 2 ------
#
# Qt's xcb plugin keeps every screen's native origin and gives it 1/dpr of its
# native size. A raw X pointer position is therefore a valid Qt coordinate
# only in a monitor's top-left corner; passed to QWidget.move() it lands at
# origin + dpr * (cursor - origin).

import os  # noqa: E402
from pathlib import Path  # noqa: E402

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
sys.path.insert(0, os.fspath(Path(__file__).resolve().parents[1] / "overlay"))

import overlay_cursor as oc  # noqa: E402

# The reporter's six screens as QScreen.geometry() gave them (Cinnamon, X11,
# Xft.dpi 192, devicePixelRatio 2.0): name, x, y, width, height.
ISSUE224_SCREENS = [
    ("DP-2", 7680, 4320, 1920, 1080),
    ("DP-6", 11520, 2160, 1920, 1080),
    ("DP-0", 3840, 4320, 1920, 1080),
    ("DP-4", 11520, 4320, 1920, 1080),
    ("DP-1-2", 0, 0, 3840, 2160),
    ("DP-1-1-8", 7680, 2160, 1920, 1080),
]
# The same layout at 96 dpi: Qt geometry is the native geometry.
ISSUE224_SCREENS_UNSCALED = [(n, x, y, w * 2, h * 2) for n, x, y, w, h in ISSUE224_SCREENS]


def _qt_from_native(x, y, screens, dpr):
    """QCursor.pos() for a native X pointer position."""
    for _name, sx, sy, w, h in screens:
        if sx <= x < sx + w * dpr and sy <= y < sy + h * dpr:
            return (sx + int((x - sx) / dpr + 0.5), sy + int((y - sy) / dpr + 0.5))
    return None


def _native_from_qt(x, y, screens, dpr):
    """Where the X server shows a point handed to QWidget.move()."""
    for _name, sx, sy, w, h in screens:
        if sx <= x < sx + w and sy <= y < sy + h:
            return (sx + (x - sx) * dpr, sy + (y - sy) * dpr)
    return None


class _FakeScreen:
    def __init__(self, x, y, w, h):
        from PyQt6.QtCore import QRect
        self._rect = QRect(x, y, w, h)

    def geometry(self):
        return self._rect


def _pointer(monkeypatch, native, screens, dpr):
    """Put the X pointer at `native`: the raw reading returns it, and Qt
    (QCursor.pos() and the screen list, as the real readers use them) sees
    it the way the xcb plugin would."""
    from PyQt6.QtCore import QPoint
    from PyQt6.QtGui import QCursor
    from PyQt6.QtWidgets import QApplication

    qt = _qt_from_native(*native, screens, dpr) or (0, 0)
    app = type("App", (), {"screens": lambda self: [_FakeScreen(x, y, w, h) for _n, x, y, w, h in screens]})()
    monkeypatch.setattr(oc, "get_cursor_position_xwayland", lambda: native)
    monkeypatch.setattr(QCursor, "pos", staticmethod(lambda: QPoint(*qt)))
    monkeypatch.setattr(QApplication, "instance", staticmethod(lambda: app))


def test_issue224_model_matches_the_reporters_measurement():
    # xdotool said 13711, 4788 where QCursor.pos() said 12616, 4554.
    assert _qt_from_native(13711, 4788, ISSUE224_SCREENS, 2) == (12616, 4554)


def test_issue224_ring_is_centred_on_the_cursor(monkeypatch):
    # The measured press: pointer at 5452, 4961 on DP-0. With the raw
    # position the ring centre came out at 7064, 5602.
    cursor = (5452, 4961)
    _pointer(monkeypatch, cursor, ISSUE224_SCREENS, 2)
    centre = _native_from_qt(*oc.get_cursor_position_for_move(), ISSUE224_SCREENS, 2)
    assert abs(centre[0] - cursor[0]) <= 1 and abs(centre[1] - cursor[1]) <= 1, centre


def test_issue224_every_screen_of_the_layout(monkeypatch):
    for _name, sx, sy, w, h in ISSUE224_SCREENS:
        # The last point is the screen's last native pixel, where a pointer
        # pushed against the right or bottom edge sits. Qt rounds half up,
        # so it reports that pixel one past its own screen (measured on
        # Xvfb, Qt 6.11: native 3839,2159 reads 1920,1080 on 1920x1080).
        for fx, fy in [(0.0, 0.0), (0.5, 0.5), (0.9, 0.3), (0.999, 0.999), (1.0, 0.5), (0.5, 1.0), (1.0, 1.0)]:
            cursor = (min(sx + int(w * 2 * fx), sx + w * 2 - 1), min(sy + int(h * 2 * fy), sy + h * 2 - 1))
            if cursor == (0, 0):
                continue  # QCursor.pos() at the origin is taken for "no answer"
            _pointer(monkeypatch, cursor, ISSUE224_SCREENS, 2)
            centre = _native_from_qt(*oc.get_cursor_position_for_move(), ISSUE224_SCREENS, 2)
            assert centre is not None, f"{cursor} is on no Qt screen"
            assert abs(centre[0] - cursor[0]) <= 1 and abs(centre[1] - cursor[1]) <= 1, (cursor, centre)


def test_issue224_nothing_changes_without_scaling(monkeypatch):
    # 96 dpi: both readings are the same point, as before.
    for cursor in [(5452, 4961), (13711, 4788), (0, 0), (15359, 6479)]:
        _pointer(monkeypatch, cursor, ISSUE224_SCREENS_UNSCALED, 1)
        assert oc.get_cursor_position_for_move() == cursor


def test_issue224_raw_pointer_stays_the_fallback(monkeypatch):
    # Qt has no answer (0,0, or a point well outside every screen): the raw
    # reading is used, as it always was.
    from PyQt6.QtCore import QPoint
    from PyQt6.QtGui import QCursor

    _pointer(monkeypatch, (5452, 4961), ISSUE224_SCREENS, 2)
    for qt_reading in [(0, 0), (6000, 4700), (-50, -50)]:
        monkeypatch.setattr(QCursor, "pos", staticmethod(lambda p=qt_reading: QPoint(*p)))
        assert oc.get_cursor_position_for_move() == (5452, 4961), qt_reading
    monkeypatch.setattr(oc, "get_cursor_position_xwayland", lambda: None)
    assert oc.get_cursor_position_for_move() is None


def test_issue224_snap_only_reaches_one_pixel():
    screen = [(3840, 4320, 1920, 1080)]
    assert oc._snap_to_screen_edge(5760, 4700, screen) == (5759, 4700)   # one past the right edge
    assert oc._snap_to_screen_edge(4000, 5400, screen) == (4000, 5399)   # one past the bottom edge
    assert oc._snap_to_screen_edge(5760, 5400, screen) == (5759, 5399)   # the corner
    assert oc._snap_to_screen_edge(4000, 4700, screen) == (4000, 4700)   # inside: untouched
    assert oc._snap_to_screen_edge(5761, 4700, screen) is None           # two past: not a rounding artefact
    assert oc._snap_to_screen_edge(3838, 4700, screen) is None


def test_issue224_the_fallthrough_branch_uses_that_reading():
    source = (Path(__file__).resolve().parents[1] / "overlay" / "juhradial-overlay.py").read_text(encoding="utf-8")
    branch = source.split("elif not IS_HYPRLAND and not IS_GNOME and _HAS_XWAYLAND:")[1].split("# Detect which monitor")[0]
    assert "get_cursor_position_for_move()" in branch
    assert "get_cursor_position_xwayland()" not in branch
