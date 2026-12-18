"""The radial menu and QT_QPA_PLATFORM.

The menu needs the xcb platform for itself (window placement goes through
XWayland), and sets QT_QPA_PLATFORM to get it. What it starts must not
inherit that: Settings then ran under XWayland when opened from the tray and
natively when opened from the app menu, and every Qt program started from a
slice was forced onto XWayland (blurry at fractional scale). Qt reads the
variable once, when the application object is created, so the session's own
value goes back into the environment right after that.
"""

import ast
import sys
from pathlib import Path

OVERLAY_DIR = Path(__file__).resolve().parents[1] / "overlay"
if str(OVERLAY_DIR) not in sys.path:
    sys.path.insert(0, str(OVERLAY_DIR))


def test_the_menu_takes_xcb_and_remembers_an_unset_session_value():
    from overlay_layer_shell import select_qt_platform

    env = {}
    assert select_qt_platform(None, env) is None
    assert env["QT_QPA_PLATFORM"] == "xcb;wayland"


def test_the_menu_remembers_the_value_the_session_had():
    from overlay_layer_shell import select_qt_platform

    env = {"QT_QPA_PLATFORM": "wayland"}
    assert select_qt_platform(None, env) == "wayland"
    assert env["QT_QPA_PLATFORM"] == "xcb;wayland"


def test_the_layer_shell_menu_stays_off_xcb():
    from overlay_layer_shell import select_qt_platform

    env = {}
    select_qt_platform(object(), env)
    assert env["QT_QPA_PLATFORM"] == "wayland;offscreen"


def test_an_unset_session_value_is_unset_again_for_what_the_menu_starts():
    from overlay_layer_shell import restore_session_qt_platform, select_qt_platform

    for layer_shell in (None, object()):
        env = {"WAYLAND_DISPLAY": "wayland-0"}
        restore_session_qt_platform(select_qt_platform(layer_shell, env), env)
        assert env == {"WAYLAND_DISPLAY": "wayland-0"}


def test_a_session_value_comes_back_for_what_the_menu_starts():
    from overlay_layer_shell import restore_session_qt_platform, select_qt_platform

    env = {"QT_QPA_PLATFORM": "wayland;xcb"}
    restore_session_qt_platform(select_qt_platform(None, env), env)
    assert env == {"QT_QPA_PLATFORM": "wayland;xcb"}


def test_the_session_value_goes_back_as_soon_as_the_application_exists():
    """Nothing may run between creating the QApplication and the restore: the
    tray, the D-Bus object and the first menu can all start a program."""
    tree = ast.parse((OVERLAY_DIR / "juhradial-overlay.py").read_text(encoding="utf-8"))
    main = next(node for node in tree.body
                if isinstance(node, ast.If) and ast.unparse(node.test) == "__name__ == '__main__'")
    assert ast.unparse(main.body[0]) == "app = QApplication(sys.argv)"
    assert ast.unparse(main.body[1]).startswith("restore_session_qt_platform("), ast.unparse(main.body[1])
    # The value the session had is taken where the menu's own value is set,
    # and nothing else in the script writes the variable.
    source = ast.unparse(tree)
    assert "select_qt_platform(_LAYER_SHELL)" in source
    assert "environ['QT_QPA_PLATFORM']" not in source
