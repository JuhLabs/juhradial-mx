"""Settings and a graphics context that cannot be created.

Qt Quick ends the process with qFatal (a core dump, no window) when the scene
graph cannot get its graphics backend and nothing listens to
QQuickWindow.sceneGraphError. That is what a GPU driver updated without a
reboot does, and some remote desktops and VMs without GL. Settings starts
once more on the software renderer instead, and gives up with a message if
that fails as well.

QT_XCB_GL_INTEGRATION=none takes OpenGL away from the xcb platform on any
machine, so the failure is repeatable on a healthy graphics stack. It needs
an X server: the tests start Xvfb and are skipped where it is not installed.
"""

import importlib.util
import os
import select
import shutil
import signal
import subprocess
import sys
from pathlib import Path

import pytest

MAIN = Path(__file__).resolve().parents[1] / "settings-qt" / "main.py"
RETRY = "JUHRADIAL_SETTINGS_SOFTWARE_RETRY"

pytest.importorskip("PyQt6.QtQml")


@pytest.fixture(scope="module")
def display():
    xvfb = shutil.which("Xvfb")
    if not xvfb:
        pytest.skip("needs Xvfb")
    read_fd, write_fd = os.pipe()
    server = subprocess.Popen(
        [xvfb, "-displayfd", str(write_fd), "-screen", "0", "1280x800x24", "-nolisten", "tcp"],
        pass_fds=(write_fd,), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    os.close(write_fd)
    try:
        ready, _, _ = select.select([read_fd], [], [], 20)
        assert ready, "Xvfb did not report a display"
        number = os.read(read_fd, 16).decode().strip()
        yield f":{number}"
    finally:
        os.close(read_fd)
        server.terminate()
        server.wait(timeout=10)


def _settings(display, tmp_path, stderr=subprocess.PIPE, **extra):
    """One screenshot run of Settings on xcb with OpenGL taken away."""
    env = {k: v for k, v in os.environ.items()
           if k not in ("WAYLAND_DISPLAY", "QT_QUICK_BACKEND", "QSG_RHI_BACKEND", RETRY)}
    shot = tmp_path / "settings.png"
    env.update(DISPLAY=display, QT_QPA_PLATFORM="xcb", QT_XCB_GL_INTEGRATION="none",
               JUH_SHOT=str(shot), JUH_SHOT_DELAY="600",
               HOME=str(tmp_path), XDG_CONFIG_HOME=str(tmp_path / "config"),
               XDG_CACHE_HOME=str(tmp_path / "cache"), XDG_DATA_HOME=str(tmp_path / "data"))
    env.update(extra)
    result = subprocess.run([sys.executable, str(MAIN)], env=env, cwd=tmp_path,
                            stdout=subprocess.PIPE, stderr=stderr, text=True, timeout=180)
    return result, shot


def test_settings_starts_again_on_the_software_renderer(display, tmp_path):
    result, shot = _settings(display, tmp_path)
    output = result.stdout + result.stderr
    assert result.returncode != -signal.SIGABRT, "Settings aborted:\n" + output
    assert result.returncode == 0, output
    assert shot.exists() and shot.stat().st_size > 10_000, output
    assert "software renderer" in result.stderr, output
    assert not list(tmp_path.glob("core*")), "a core dump was written"


def test_settings_gives_up_when_the_second_start_fails_too(display, tmp_path):
    # The marker of a second start, but OpenGL is asked for again: the retry
    # itself has failed, and there is no third start.
    result, shot = _settings(display, tmp_path, **{RETRY: "1"})
    output = result.stdout + result.stderr
    assert result.returncode == 1, output
    assert not shot.exists(), output
    assert "Giving up" in result.stderr, output


def test_what_settings_starts_does_not_inherit_the_second_start():
    # The renderer and the marker reach the second start through the
    # environment. Left there, a restart from Settings and every program the
    # ring opens afterwards would run on the software renderer too.
    spec = importlib.util.spec_from_file_location("settings_main", MAIN)
    settings_main = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(settings_main)

    second_start = {RETRY: "1", "QT_QUICK_BACKEND": "software", "LANG": "C"}
    assert settings_main._software_start(second_start) is True
    assert second_start == {"LANG": "C"}

    # A software renderer the user set is theirs: it stays, and a failure on
    # it is final all the same.
    asked_for = {"QT_QUICK_BACKEND": "software"}
    assert settings_main._software_start(asked_for) is True
    assert asked_for == {"QT_QUICK_BACKEND": "software"}

    assert settings_main._software_start({"LANG": "C"}) is False


def test_a_stderr_nobody_reads_does_not_turn_the_fallback_into_a_crash(display, tmp_path):
    # The message is written from a Qt slot, and PyQt aborts the process when
    # a slot raises. A parent that has gone away leaves stderr a broken pipe.
    read_fd, write_fd = os.pipe()
    os.close(read_fd)
    try:
        result, shot = _settings(display, tmp_path, stderr=write_fd)
    finally:
        os.close(write_fd)
    assert result.returncode == 0, result.stdout
    assert shot.exists() and shot.stat().st_size > 10_000
