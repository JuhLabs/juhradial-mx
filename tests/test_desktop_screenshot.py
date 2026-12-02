"""Native screenshot actions stay native. Portal actions are separate modes."""
import json
from pathlib import Path
import os
import shlex
import sys
import tempfile
import unittest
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

    def test_missing_preset_falls_back_without_replacing_an_installed_tool(self):
        import shutil
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"), \
                patch.object(actions, "ACTIVE_APP", ""), \
                patch.dict(os.environ, {"XDG_CURRENT_DESKTOP": "GNOME"}, clear=False):
            slices = []
            for command in ("spectacle", "spectacle --region", "/opt/Capture", "flameshot gui"):
                slices.append(dict(action_id="screenshot", type="exec", command=command, label="Screenshot"))
            while len(slices) < 8:
                slices.append(dict(action_id="none", type="none", command="", label="Do Nothing"))
            actions.CONFIG_FILE.write_text(json.dumps({"radial_menu": {"slices": slices}}))

            def installed(name):
                return "/usr/bin/" + name

            with patch.object(shutil, "which", side_effect=installed):
                loaded = actions.load_actions_from_config()
            self.assertEqual([item[2] for item in loaded[:4]],
                             ["spectacle", "spectacle --region", "/opt/Capture", "flameshot gui"])

            def gnome_only(name):
                return "/usr/bin/gnome-screenshot" if name == "gnome-screenshot" else None

            with patch.object(shutil, "which", side_effect=gnome_only):
                loaded = actions.load_actions_from_config()
            self.assertEqual(loaded[0][2], "gnome-screenshot --interactive")
            self.assertEqual(loaded[1][2], "spectacle --region")
            self.assertEqual(loaded[2][2], "/opt/Capture")

            with patch.object(shutil, "which", return_value=None), \
                    patch("importlib.util.find_spec", return_value=object()):
                loaded = actions.load_actions_from_config()
            self.assertIn("portal_screenshot.py", loaded[0][2])
            self.assertIn("--output", loaded[0][2])
            self.assertIn("clipboard", loaded[0][2])
            self.assertEqual(loaded[1][2], "spectacle --region")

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
