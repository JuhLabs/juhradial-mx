#!/usr/bin/env python3
"""Adjustable transparency for the Action Ring (issue #223): `radial.opacity`
(40 to 100 %, default 100) thins the ring's background only. Icons, labels
and highlights stay solid.

Run: QT_QPA_PLATFORM=offscreen python3 -m pytest tests/test_ring_opacity.py -q
"""
import ast
import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, os.fspath(ROOT / "overlay"))

import overlay_actions  # noqa: E402


@pytest.mark.parametrize("value, factor", [
    (100, 1.0), (40, 0.4), (70, 0.7), (55.0, 0.55), ("60", 0.6),
    (10, 0.4), (0, 0.4), (-5, 0.4),          # never below the readable floor
    (250, 1.0),                              # never above solid
    (None, 1.0), ("thin", 1.0), (True, 1.0), (float("nan"), 1.0), ([], 1.0),
])
def test_config_value_becomes_a_painter_factor(value, factor):
    assert overlay_actions.ring_opacity_from(value) == pytest.approx(factor)


def test_opacity_is_read_from_config_and_defaults_to_solid(tmp_path, monkeypatch):
    # config_paths binds CONFIG_FILE at import; patch the overlay binding so
    # Path.home changes alone cannot miss a custom XDG layout in tests.
    cfg = tmp_path / "config.json"
    monkeypatch.setattr(overlay_actions, "CONFIG_FILE", cfg)
    assert overlay_actions.load_ring_opacity() == 1.0, "no config file"
    cfg.write_text(json.dumps({"radial": {"minimal_mode": False}}))
    assert overlay_actions.load_ring_opacity() == 1.0, "key not set: today's look"
    cfg.write_text(json.dumps({"radial": {"opacity": 55}}))
    assert overlay_actions.load_ring_opacity() == pytest.approx(0.55)
    cfg.write_text("{ not json")
    assert overlay_actions.load_ring_opacity() == 1.0


def _mixin_method(name, namespace):
    module = ast.parse((ROOT / "overlay" / "overlay_painting.py").read_text(encoding="utf-8"))
    cls = next(n for n in module.body if isinstance(n, ast.ClassDef) and n.name == "RadialMenuPaintingMixin")
    fn = next(n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name == name)
    exec(compile(ast.Module(body=[fn], type_ignores=[]), f"<{name}>", "exec"), namespace)
    return namespace[name]


def _ring_alpha(monkeypatch, opacity):
    """Alpha of a pixel on the vector ring's disc, painted at `opacity`."""
    pytest.importorskip("PyQt6.QtGui")
    from PyQt6.QtCore import QPointF, Qt
    from PyQt6.QtGui import QBrush, QColor, QGuiApplication, QImage, QPainter, QPen

    app = QGuiApplication.instance() or QGuiApplication([])
    monkeypatch.setattr(overlay_actions, "RING_OPACITY", opacity, raising=False)
    monkeypatch.setattr(overlay_actions, "WHEEL_MATERIAL", None, raising=False)
    monkeypatch.setattr(overlay_actions, "COLORS", {"base": "#202020", "surface2": "#606060"}, raising=False)
    namespace = {"overlay_actions": overlay_actions, "QColor": QColor, "QBrush": QBrush, "QPen": QPen,
                 "QPointF": QPointF, "Qt": Qt}
    stub = SimpleNamespace(_get_outer_radius=lambda: 100)
    stub._ring_opacity = _mixin_method("_ring_opacity", namespace).__get__(stub)
    draw = _mixin_method("_draw_ring_background", namespace).__get__(stub)
    image = QImage(300, 300, QImage.Format.Format_ARGB32_Premultiplied)
    image.fill(Qt.GlobalColor.transparent)
    painter = QPainter(image)
    draw(painter, 150, 150)
    painter.end()
    del app
    return image.pixelColor(150, 100).alpha()   # on the disc, away from the shadow's own edge


def _over(*alphas):
    """Alpha (0..255) of layers painted over each other."""
    clear = 1.0
    for a in alphas:
        clear *= 1.0 - a / 255.0
    return 255.0 * (1.0 - clear)


def test_ring_background_is_painted_at_the_chosen_opacity(monkeypatch):
    # The sampled pixel is under the shadow (alpha 100) and the fill (235).
    # Each layer is thinned by the setting, so they compose to a little more
    # than the setting times the solid value.
    assert _ring_alpha(monkeypatch, 1.0) == pytest.approx(_over(100, 235), abs=2), "100 % is today's look"
    assert _ring_alpha(monkeypatch, 0.4) == pytest.approx(_over(0.4 * 100, 0.4 * 235), abs=2)
    assert _ring_alpha(monkeypatch, 0.7) == pytest.approx(_over(0.7 * 100, 0.7 * 235), abs=2)


def test_only_the_background_follows_the_setting():
    painting = (ROOT / "overlay" / "overlay_painting.py").read_text(encoding="utf-8")
    # Three places draw background: the vector disc, the 3D wheel image, the centre disc.
    assert painting.count("p.setOpacity(p.opacity() * self._ring_opacity())") == 3
    assert painting.count("overlay_actions.RING_OPACITY") == 1, "read in one place"
    # Icons, slice highlights, flashes and the submenu are drawn outside those.
    for name in ("_draw_3d_icon", "_draw_slice", "_draw_minimal_icon", "_draw_flash", "_draw_submenu", "_draw_3d_slice_highlight"):
        module = ast.parse(painting)
        cls = next(n for n in module.body if isinstance(n, ast.ClassDef) and n.name == "RadialMenuPaintingMixin")
        fn = next(n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name == name)
        assert "RING_OPACITY" not in ast.unparse(fn), name


def test_the_simplified_wheel_keeps_its_centre_solid(monkeypatch):
    # No ring is drawn there, and Settings greys the slider out: a value
    # saved earlier must not thin the one disc the label sits on.
    opacity = _mixin_method("_ring_opacity", {"overlay_actions": overlay_actions}).__get__(SimpleNamespace())
    monkeypatch.setattr(overlay_actions, "RING_OPACITY", 0.5, raising=False)
    monkeypatch.setattr(overlay_actions, "MINIMAL_MODE", False)
    assert opacity() == 0.5
    monkeypatch.setattr(overlay_actions, "MINIMAL_MODE", True)
    assert opacity() == 1.0


def test_the_menu_rereads_the_setting_each_time_it_opens():
    overlay = (ROOT / "overlay" / "juhradial-overlay.py").read_text(encoding="utf-8")
    assert "overlay_actions.RING_OPACITY = overlay_actions.load_ring_opacity()" in overlay


def test_the_slider_says_what_background_blur_does_to_it():
    # KWin's blur (on by default on KDE) frosts whatever shows through, so at
    # 40 % the ring changes tint but nothing behind it is recognisable and the
    # slider looks broken. Measured on a Plasma desktop over a striped
    # backdrop: 36 % of its contrast shows at 40 % with blur off, 2 % with
    # blur on. The row says so wherever the blur setting exists, naming that
    # setting by its own (translated) label.
    page = (ROOT / "settings-qt" / "qml" / "pages" / "SettingsPage.qml").read_text(encoding="utf-8")
    row = page.split('label: qsTr("Ring opacity")')[1].split("SettingRow {")[0]
    assert "Backend.isKde" in row
    assert "frosted" in row and '.arg(qsTr("Menu background blur"))' in row
    assert page.count('qsTr("How solid the ring\'s background is. Icons and labels stay solid")') == 1, \
        "the plain description stays for desktops without blur"
