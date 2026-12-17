"""GTK fallback Point & Scroll saves the wheel mode and SmartShift sensitivity.

Both handlers only updated the in-memory config, so the daemon re-applied the
old wheel mode from config.json on the next reconnect. GTK is not importable
headless, so the handlers are checked in the source.
"""
import ast
import pathlib

SRC = pathlib.Path(__file__).resolve().parents[1] / "overlay" / "settings_page_scroll.py"


def _config_set_calls(method):
    tree = ast.parse(SRC.read_text())
    fn = next(n for n in ast.walk(tree)
              if isinstance(n, ast.FunctionDef) and n.name == method)
    return [c for c in ast.walk(fn)
            if isinstance(c, ast.Call) and isinstance(c.func, ast.Attribute)
            and c.func.attr == "set" and getattr(c.func.value, "id", None) == "config"]


def _saves(call):
    return any(k.arg == "auto_save" and getattr(k.value, "value", None) is True
               for k in call.keywords)


def test_wheel_mode_change_is_saved():
    calls = _config_set_calls("_on_mode_changed")
    assert calls and all(_saves(c) for c in calls)


def test_sensitivity_change_is_saved():
    calls = _config_set_calls("_on_sensitivity_changed")
    assert calls and all(_saves(c) for c in calls)
