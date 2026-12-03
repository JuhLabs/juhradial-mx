"""Native screenshot actions stay native. Portal actions are separate modes."""
import io
import json
from pathlib import Path
import os
import shlex
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "overlay"))
import overlay_actions as actions
import portal_screenshot as portal
import settings_constants as constants

# 1x1 RGBA PNG.
PNG = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489"
    "0000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082"
)


class NativeScreenshotTest(unittest.TestCase):
    def test_saved_screenshot_action_keeps_its_command(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"), \
                patch.object(actions, "ACTIVE_APP", ""):
            slices = []
            for command in ("spectacle", "spectacle --region", "/opt/Capture", "flameshot gui"):
                slices.append(dict(action_id="screenshot", type="exec", command=command, label="Screenshot"))
            while len(slices) < 8:
                slices.append(dict(action_id="none", type="none", command="", label="Do Nothing"))
            actions.CONFIG_FILE.write_text(json.dumps({"radial_menu": {"slices": slices}}))
            before = actions.CONFIG_FILE.read_bytes()
            with patch("shutil.which", return_value="/usr/bin/spectacle"):
                loaded = actions.load_actions_from_config()
            self.assertEqual([item[2] for item in loaded[:4]],
                             ["spectacle", "spectacle --region", "/opt/Capture", "flameshot gui"])
            self.assertEqual(actions.CONFIG_FILE.read_bytes(), before)
            self.assertEqual(actions.DEFAULT_ACTIONS[4][2], "spectacle")

    def _slices(self, entries):
        slices = [
            dict(action_id=action_id, type="exec", command=command, label="Screenshot")
            for action_id, command in entries
        ]
        while len(slices) < 8:
            slices.append(dict(action_id="none", type="none", command="", label="Do Nothing"))
        return slices

    def _load(self, entries, active_app="", profiles=None):
        actions.CONFIG_FILE.write_text(json.dumps({
            "radial_menu": {"slices": self._slices(entries)},
        }))
        if profiles is not None:
            actions.PROFILES_FILE.write_text(json.dumps(profiles))
        with patch.object(actions, "ACTIVE_APP", active_app):
            return actions.load_actions_from_config()

    def _started_argv(self, command):
        with patch.object(actions.subprocess, "Popen") as popen:
            started = actions.launch_configured_command(command)
        self.assertTrue(started)
        self.assertEqual(popen.call_count, 1)
        argv = popen.call_args.args[0]
        self.assertNotIn("portal_screenshot.py", " ".join(argv))
        return argv

    def test_missing_tool_is_launched_unchanged_when_another_tool_exists(self):
        import shutil
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"), \
                patch.dict(os.environ, {"XDG_CURRENT_DESKTOP": "GNOME"}, clear=False):
            entries = (
                ("screenshot", "spectacle"),
                ("screenshot", "spectacle --region"),
                ("screenshot", "/opt/Capture"),
                ("screenshot", "flameshot gui --delay 2"),
            )

            def installed(name):
                return "/usr/bin/" + name

            with patch.object(shutil, "which", side_effect=installed):
                loaded = self._load(entries)
            self.assertEqual(
                [item[2] for item in loaded[:4]],
                ["spectacle", "spectacle --region", "/opt/Capture", "flameshot gui --delay 2"],
            )
            self.assertEqual(self._started_argv(loaded[0][2]), ["spectacle"])

            def others_only(name):
                return None if name == "spectacle" else "/usr/bin/" + name

            with patch.object(shutil, "which", side_effect=others_only), \
                    patch("importlib.util.find_spec", return_value=object()):
                loaded = self._load(entries)
            self.assertEqual(loaded[0][2], "spectacle")
            self.assertEqual(self._started_argv(loaded[0][2]), ["spectacle"])
            self.assertEqual(self._started_argv(loaded[1][2]), ["spectacle", "--region"])
            self.assertEqual(self._started_argv(loaded[2][2]), ["/opt/Capture"])
            self.assertEqual(
                self._started_argv(loaded[3][2]),
                ["flameshot", "gui", "--delay", "2"],
            )

    def test_no_native_tool_and_portal_dependency_still_keep_the_command(self):
        import shutil
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"), \
                patch.object(shutil, "which", return_value=None), \
                patch("importlib.util.find_spec", return_value=object()), \
                patch.dict(os.environ, {"XDG_CURRENT_DESKTOP": "GNOME"}, clear=False):
            before_entries = (
                ("screenshot", "gnome-screenshot --interactive"),
                ("screenshot", "cosmic-screenshot"),
                ("screenshot", "flameshot gui"),
                ("screenshot", "spectacle"),
            )
            actions.CONFIG_FILE.write_text(json.dumps({
                "radial_menu": {"slices": self._slices(before_entries)},
            }))
            saved = actions.CONFIG_FILE.read_bytes()
            loaded = self._load(before_entries)
            self.assertEqual(actions.CONFIG_FILE.read_bytes(), saved)
            expected = [command for _, command in before_entries]
            for item, command in zip(loaded[:4], expected):
                self.assertEqual(item[2], command)
                argv = self._started_argv(item[2])
                self.assertEqual(argv, shlex.split(command))
                self.assertNotIn("--output", argv)

    def test_flatpak_sandbox_path_still_dispatches_the_configured_command(self):
        import shutil
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"), \
                patch.object(shutil, "which", return_value=None), \
                patch("importlib.util.find_spec", return_value=object()), \
                patch.dict(os.environ, {
                    "FLATPAK_ID": "org.juhlabs.JuhRadialMX",
                    "XDG_CURRENT_DESKTOP": "KDE",
                }, clear=False):
            loaded = self._load((
                ("screenshot", "spectacle"),
                ("screenshot", "/usr/bin/spectacle -r"),
            ))
            self.assertEqual(self._started_argv(loaded[0][2]), ["spectacle"])
            self.assertEqual(self._started_argv(loaded[1][2]), ["/usr/bin/spectacle", "-r"])

    def test_default_and_profile_screenshot_commands_are_what_gets_launched(self):
        import shutil
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"), \
                patch.object(shutil, "which", return_value=None), \
                patch("importlib.util.find_spec", return_value=object()):
            actions.CONFIG_FILE.write_text("")
            with patch.object(actions, "ACTIVE_APP", ""):
                defaults = actions.resolved_default_actions()
            self.assertEqual(defaults[4][2], "spectacle")
            self.assertEqual(self._started_argv(defaults[4][2]), ["spectacle"])

            global_entries = (("screenshot", "flameshot gui"),) 
            profile = self._slices((("screenshot", "spectacle --region"),))
            loaded = self._load(
                global_entries,
                active_app="org.kde.kwrite",
                profiles={"hardware": {"org.kde.kwrite": {"slices": profile}}},
            )
            self.assertEqual(loaded[0][2], "spectacle --region")
            self.assertEqual(self._started_argv(loaded[0][2]), ["spectacle", "--region"])
            with patch.object(actions, "ACTIVE_APP", ""):
                global_loaded = actions.load_actions_from_config()
            self.assertEqual(global_loaded[0][2], "flameshot gui")
            self.assertEqual(self._started_argv(global_loaded[0][2]), ["flameshot", "gui"])

    def test_portal_actions_dispatch_their_own_helper(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            entries = [("screenshot", "spectacle")]
            entries.extend(
                (action_id, f"juhradial-portal-screenshot --output {mode}")
                for action_id, mode in actions.PORTAL_SCREENSHOT_MODES.items()
            )
            loaded = self._load(entries)
            self.assertEqual(self._started_argv(loaded[0][2]), ["spectacle"])
            for action, mode in zip(loaded[1:4], actions.PORTAL_SCREENSHOT_MODES.values()):
                with patch.object(actions.subprocess, "Popen") as popen:
                    self.assertTrue(actions.launch_configured_command(action[2]))
                argv = popen.call_args.args[0]
                self.assertEqual(argv[0], sys.executable)
                self.assertTrue(argv[1].endswith("portal_screenshot.py"))
                self.assertEqual(argv[2:], ["--output", mode])

    def test_missing_and_denied_commands_are_reported_without_a_substitute(self):
        with patch.object(
            actions.subprocess, "Popen",
            side_effect=PermissionError(13, "Permission denied", "spectacle"),
        ) as popen:
            output = io.StringIO()
            with redirect_stdout(output):
                started = actions.launch_configured_command("spectacle --region")
        self.assertFalse(started)
        self.assertEqual(popen.call_args.args[0], ["spectacle", "--region"])
        self.assertIn("Error executing action", output.getvalue())
        self.assertNotIn("portal_screenshot.py", output.getvalue())

        output = io.StringIO()
        with redirect_stdout(output):
            started = actions.launch_configured_command(
                "juhradial-missing-screenshot-bin --region")
        self.assertFalse(started)
        self.assertIn("Error executing action", output.getvalue())
        self.assertIn("juhradial-missing-screenshot-bin", output.getvalue())
        self.assertNotIn("portal_screenshot.py", output.getvalue())

    def test_overlay_exec_reaches_the_shared_launcher(self):
        import ast
        source = Path(__file__).resolve().parents[1] / "overlay" / "juhradial-overlay.py"
        tree = ast.parse(source.read_text(encoding="utf-8"))
        methods = {
            node.name: node
            for node in ast.walk(tree)
            if isinstance(node, ast.FunctionDef)
            and node.name in {"_execute_action", "_execute_subaction"}
        }
        self.assertEqual(set(methods), {"_execute_action", "_execute_subaction"})
        for method in methods.values():
            exec_calls = []
            for node in ast.walk(method):
                if not isinstance(node, ast.Call):
                    continue
                func = node.func
                if isinstance(func, ast.Attribute) and func.attr == "launch_configured_command":
                    exec_calls.append(node)
            self.assertEqual(len(exec_calls), 1, method.name)

    def test_portal_actions_are_separate_and_custom_commands_stay(self):
        for action_id, mode in actions.PORTAL_SCREENSHOT_MODES.items():
            resolved = actions.resolve_portal_screenshot_command(
                action_id, f"juhradial-portal-screenshot --output {mode}")
            argv = shlex.split(resolved)
            self.assertEqual(argv[0], sys.executable)
            self.assertTrue(argv[1].endswith("portal_screenshot.py"))
            self.assertEqual(argv[2:], ["--output", mode])
            self.assertEqual(actions.resolve_portal_screenshot_command(action_id, "my-tool --now"), "my-tool --now")
        self.assertEqual(actions.resolve_portal_screenshot_command("screenshot", "spectacle"), "spectacle")

    def test_pickers_offer_native_and_portal_actions(self):
        button_ids = [item[0] for item in constants._BASE_BUTTON_ACTIONS]
        radial_ids = [item[0] for item in constants._BASE_RADIAL_ACTIONS]
        for action_id in ("screenshot", *actions.PORTAL_SCREENSHOT_MODES):
            self.assertIn(action_id, button_ids)
            self.assertIn(action_id, radial_ids)
        screenshot = next(item for item in constants._BASE_RADIAL_ACTIONS if item[0] == "screenshot")
        self.assertNotIn("portal", screenshot[4])
        portal_action = next(item for item in constants._BASE_RADIAL_ACTIONS
                             if item[0] == "screenshot_portal_both")
        self.assertEqual(portal_action[4], "juhradial-portal-screenshot --output both")


class ScreenshotOutputTest(unittest.TestCase):
    def test_png_and_suggested_name(self):
        self.assertTrue(portal.valid_png(PNG))
        self.assertFalse(portal.valid_png(PNG[:-8] + b"partial"))
        moment = __import__("datetime").datetime(2026, 12, 1, 13, 45, 0)
        self.assertEqual(portal.suggested_name(moment), "Screenshot_2026-12-01_13-45-00.png")

    def test_unreadable_screenshot_is_not_reported_as_a_cancel(self):
        self.assertEqual(portal.screenshot_status(0, "document portal denied"), 5)
        self.assertEqual(portal.screenshot_status(1), 1)
        self.assertEqual(portal.screenshot_status(2), 2)
        self.assertEqual(portal.screenshot_status(9), 2)
        with patch.object(portal, "capture_png", return_value=(5, None)), \
                patch.object(portal, "deliver") as deliver, \
                patch.object(portal, "notify") as notify:
            self.assertEqual(portal.run(["--output", "clipboard"]), 1)
        deliver.assert_not_called()
        notify.assert_called_once()

    def test_clipboard_holder_outlives_the_caller(self):
        with tempfile.TemporaryDirectory() as tmp:
            sink = Path(tmp) / "clip.png"
            env = dict(os.environ, JUH_CLIPBOARD_SINK=str(sink))
            completed = __import__("subprocess").run(
                [sys.executable, str(Path(portal.__file__)), "--serve-clipboard"],
                input=PNG, env=env, check=False, capture_output=True)
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertEqual(sink.read_bytes(), PNG)
            self.assertIn(b"ready", completed.stdout)

    def test_cancel_does_not_copy_or_save(self):
        with patch.object(portal, "capture_png", return_value=(1, None)), \
                patch.object(portal, "deliver") as deliver, \
                patch.object(portal, "notify") as notify:
            self.assertEqual(portal.run(["--output", "both"]), 2)
            deliver.assert_not_called()
            notify.assert_not_called()

    def test_denial_and_missing_portal_do_not_capture_again(self):
        with patch.object(portal, "capture_png", return_value=(4, None)), \
                patch.object(portal, "deliver") as deliver:
            self.assertEqual(portal.run(["--output", "clipboard"]), 1)
            deliver.assert_not_called()
        with patch.object(portal, "capture_png", return_value=(3, None)), \
                patch.object(portal, "deliver") as deliver:
            self.assertEqual(portal.run(["--output", "save"]), 3)
            deliver.assert_not_called()

    def test_save_cancel_preserves_clipboard_and_writes_nothing(self):
        copied = []
        with patch.object(portal, "start_clipboard_holder", side_effect=lambda png: copied.append(png)), \
                patch.object(portal, "save_png", return_value=2), \
                patch.object(portal, "notify"):
            self.assertEqual(portal.deliver(PNG, "both"), 0)
            self.assertEqual(copied, [PNG])

    def test_save_cancel_alone_does_not_claim_success(self):
        with patch.object(portal, "capture_png", return_value=(0, PNG)), \
                patch.object(portal, "save_png", return_value=2), \
                patch.object(portal, "notify") as notify:
            self.assertEqual(portal.run(["--output", "save"]), 2)
            notify.assert_not_called()

    def test_save_writes_the_chosen_uri_and_rejects_a_bad_image(self):
        if portal.Gio is None:
            self.skipTest("GIO is not installed")
        with tempfile.TemporaryDirectory() as tmp:
            destination = Path(tmp) / "out.png"
            uri = destination.as_uri()
            portal.write_png(uri, PNG)
            self.assertEqual(destination.read_bytes(), PNG)
            with self.assertRaises(ValueError):
                portal.write_png(uri, b"not a png")
            self.assertEqual(destination.read_bytes(), PNG)

    def test_chosen_uri_and_partial_save_failure(self):
        self.assertEqual(portal.chosen_save_uri({"uris": ["file:///tmp/a.png", "file:///tmp/b.png"]}), "file:///tmp/a.png")
        self.assertEqual(portal.chosen_save_uri({}), "")
        with patch.object(portal, "start_clipboard_holder"), \
                patch.object(portal, "save_png", return_value=1), \
                patch.object(portal, "notify"):
            self.assertEqual(portal.deliver(PNG, "both"), 0)
        with patch.object(portal, "start_clipboard_holder", side_effect=RuntimeError("clipboard down")), \
                patch.object(portal, "save_png", return_value=2), \
                patch.object(portal, "notify"):
            self.assertEqual(portal.deliver(PNG, "both"), 1)


if __name__ == "__main__":
    unittest.main()
