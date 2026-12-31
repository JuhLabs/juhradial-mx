"""Native screenshot actions stay native when installed. Portal actions are separate."""
import io
import json
from pathlib import Path
import os
import shlex
import sys
import tempfile
import unittest
from contextlib import ExitStack, redirect_stderr, redirect_stdout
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
            # Pin KDE Wayland so a bare spectacle stays usable.
            with self._routing(installed={"spectacle", "Capture", "flameshot", "/opt/Capture"},
                               gi=True, desktop="KDE", session="wayland"):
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

    def _which(self, installed):
        installed = set(installed)

        def which(name):
            if name in installed or os.path.basename(name) in installed:
                return name if "/" in name else "/usr/bin/" + os.path.basename(name)
            return None

        return which

    def _routing(self, installed=(), gi=False, sandbox=False, desktop="GNOME", session="wayland"):
        """Pin executable, PyGObject and sandbox checks. The host install is ignored."""
        import shutil

        actions._SCREENSHOT_WITHOUT_FALLBACK.clear()
        stack = ExitStack()
        stack.enter_context(patch.object(shutil, "which", side_effect=self._which(installed)))
        stack.enter_context(patch(
            "importlib.util.find_spec", return_value=object() if gi else None))
        env = {
            "XDG_CURRENT_DESKTOP": desktop,
            "XDG_SESSION_TYPE": session,
            "FLATPAK_ID": "",
            "SNAP": "",
        }
        if sandbox == "flatpak":
            env["FLATPAK_ID"] = "org.juhlabs.JuhRadialMX"
        elif sandbox == "snap":
            env["SNAP"] = "/snap/juhradial/x1"
        stack.enter_context(patch.dict(os.environ, env, clear=False))
        if sandbox is False:
            # A developer machine with /.flatpak-info must not change this case.
            stack.enter_context(patch.object(
                actions, "_sandbox_blocks_screenshot_substitution", return_value=False))
        return stack

    def _assert_portal(self, command, mode):
        argv = shlex.split(command)
        self.assertEqual(argv[0], sys.executable)
        self.assertTrue(argv[1].endswith("portal_screenshot.py"))
        self.assertEqual(argv[2:], ["--output", mode])
        joined = " ".join(argv)
        self.assertNotIn("flameshot", joined)
        self.assertNotIn("gnome-screenshot", joined)

    def test_installed_command_arguments_and_quoted_paths_stay(self):
        quoted = '"/opt/My Tools/capture" --region "file name.png"'
        with self._routing(
                installed={"spectacle", "flameshot", "/opt/Capture", "/opt/My Tools/capture"},
                gi=True, desktop="KDE", session="wayland"):
            for command in (
                "spectacle",
                "spectacle --region",
                "spectacle --region --delay 1",
                "/opt/Capture",
                "flameshot gui --delay 2",
                quoted,
            ):
                resolved = actions.resolve_screenshot_command(command)
                self.assertEqual(resolved, command)
                self.assertEqual(shlex.split(resolved), shlex.split(command))

    def test_missing_native_tool_uses_the_portal_helper_when_pygobject_exists(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            entries = (
                ("screenshot", "spectacle"),
                ("screenshot", "spectacle --region"),
                ("screenshot", "gnome-screenshot --interactive"),
                ("screenshot", "flameshot gui --delay 2"),
            )
            actions.CONFIG_FILE.write_text(json.dumps({
                "radial_menu": {"slices": self._slices(entries)},
            }))
            profiles = {"hardware": {"org.gnome.TextEditor": {"slices": self._slices(entries[:1])}}}
            actions.PROFILES_FILE.write_text(json.dumps(profiles))
            saved_config = actions.CONFIG_FILE.read_bytes()
            saved_profiles = actions.PROFILES_FILE.read_bytes()
            with self._routing(installed={"flameshot"}, gi=True, desktop="GNOME", session="wayland"):
                loaded = self._load(entries)
            self.assertEqual(actions.CONFIG_FILE.read_bytes(), saved_config)
            self.assertEqual(actions.PROFILES_FILE.read_bytes(), saved_profiles)
            self._assert_portal(loaded[0][2], "clipboard")
            self._assert_portal(loaded[1][2], "clipboard")
            self._assert_portal(loaded[2][2], "clipboard")
            self.assertEqual(loaded[3][2], "flameshot gui --delay 2")
            with patch.object(actions.subprocess, "Popen") as popen:
                self.assertTrue(actions.launch_configured_command(loaded[0][2]))
            self.assertEqual(popen.call_count, 1)
            argv = popen.call_args.args[0]
            self.assertEqual(argv[0], sys.executable)
            self.assertTrue(argv[1].endswith("portal_screenshot.py"))
            self.assertEqual(argv[2:], ["--output", "clipboard"])
            self.assertNotIn("shell", popen.call_args.kwargs)

    def test_missing_tool_uses_flameshot_when_the_portal_dependency_is_absent(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            entries = (
                ("screenshot", "spectacle"),
                ("screenshot", "gnome-screenshot --interactive"),
                ("screenshot", "/opt/Capture --area"),
            )
            with self._routing(installed={"flameshot"}, gi=False, desktop="GNOME"):
                loaded = self._load(entries)
            for item in loaded[:3]:
                self.assertEqual(item[2], "flameshot gui")
                self.assertEqual(self._started_argv(item[2]), ["flameshot", "gui"])

    def test_no_available_tool_or_fallback_is_reported_and_not_retried(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            command = "gnome-screenshot --interactive"
            actions.CONFIG_FILE.write_text(json.dumps({
                "radial_menu": {"slices": self._slices((("screenshot", command),))},
            }))
            saved = actions.CONFIG_FILE.read_bytes()
            with self._routing(installed=(), gi=False, desktop="GNOME"):
                loaded = self._load((("screenshot", command),))
                self.assertEqual(loaded[0][2], command)
                self.assertEqual(actions.CONFIG_FILE.read_bytes(), saved)
                started = []

                def popen(argv, **_kwargs):
                    started.append(list(argv))
                    if argv[0] == "notify-send":
                        return None
                    raise FileNotFoundError(2, "No such file or directory", argv[0])

                output = io.StringIO()
                with patch.object(actions.subprocess, "Popen", side_effect=popen), \
                        redirect_stdout(output):
                    launched = actions.launch_configured_command(loaded[0][2])
            self.assertFalse(launched)
            self.assertEqual(started[0], ["gnome-screenshot", "--interactive"])
            self.assertEqual(started[1][0], "notify-send")
            self.assertEqual(len(started), 2)
            notice = " ".join(started[1])
            self.assertIn("gnome-screenshot", notice)
            self.assertIn("PyGObject", notice)
            self.assertIn("Flameshot", notice)
            self.assertIn("gnome-screenshot", output.getvalue())
            self.assertNotIn("portal_screenshot.py", output.getvalue())
            for argv in started:
                self.assertNotIn("flameshot", argv)
                self.assertNotIn("spectacle", argv)

    def test_unbalanced_quotes_are_not_substituted_or_shelled(self):
        command = '"/opt/My Tools/capture'
        injected = 'spectacle; touch pwned'
        with self._routing(installed={"spectacle"}, gi=True):
            self.assertEqual(actions.resolve_screenshot_command(command), command)
            resolved = actions.resolve_screenshot_command(injected)
        self._assert_portal(resolved, "clipboard")
        output = io.StringIO()
        with redirect_stdout(output), patch.object(actions.subprocess, "Popen") as popen:
            self.assertFalse(actions.launch_configured_command(command))
        popen.assert_not_called()
        self.assertIn("Invalid command syntax", output.getvalue())
        with patch.object(actions.subprocess, "Popen") as popen:
            self.assertTrue(actions.launch_configured_command(resolved))
        self.assertIsInstance(popen.call_args.args[0], list)
        self.assertNotIn("touch", popen.call_args.args[0])
        self.assertNotIn("shell", popen.call_args.kwargs)

    def test_installed_spectacle_on_non_kde_wayland_uses_the_portal(self):
        with self._routing(
                installed={"spectacle", "flameshot"}, gi=True,
                desktop="GNOME", session="wayland"):
            self._assert_portal(actions.resolve_screenshot_command("spectacle"), "clipboard")
            self._assert_portal(
                actions.resolve_screenshot_command("spectacle --region"), "clipboard")
            # An explicit path is not the bare spectacle token; keep it.
            self.assertEqual(
                actions.resolve_screenshot_command("/usr/bin/spectacle --region"),
                "/usr/bin/spectacle --region",
            )

    def test_installed_spectacle_stays_on_kde_wayland_and_on_x11(self):
        for desktop, session in (("KDE", "wayland"), ("GNOME", "x11"), ("Hyprland", "x11")):
            with self._routing(
                    installed={"spectacle", "flameshot"}, gi=True,
                    desktop=desktop, session=session):
                self.assertEqual(actions.resolve_screenshot_command("spectacle"), "spectacle")
                self.assertEqual(
                    actions.resolve_screenshot_command("spectacle --region"),
                    "spectacle --region",
                )

    def test_cosmic_prefers_cosmic_screenshot_when_substituting(self):
        with self._routing(
                installed={"cosmic-screenshot", "flameshot"}, gi=True,
                desktop="COSMIC", session="wayland"):
            self.assertEqual(
                actions.resolve_screenshot_command("spectacle"),
                "cosmic-screenshot",
            )
            self.assertEqual(
                actions.resolve_screenshot_command("gnome-screenshot --interactive"),
                "cosmic-screenshot",
            )

    def test_flatpak_and_snap_do_not_substitute_a_missing_executable(self):
        command = "spectacle"
        explicit = "/usr/bin/spectacle -r"
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            for sandbox in ("flatpak", "snap"):
                with self._routing(installed=(), gi=True, sandbox=sandbox, desktop="GNOME"):
                    self.assertTrue(actions._sandbox_blocks_screenshot_substitution())
                    loaded = self._load((
                        ("screenshot", command),
                        ("screenshot", explicit),
                    ))
                self.assertEqual(loaded[0][2], command)
                self.assertEqual(loaded[1][2], explicit)
                self.assertEqual(self._started_argv(loaded[0][2]), ["spectacle"])
                self.assertEqual(self._started_argv(loaded[1][2]), ["/usr/bin/spectacle", "-r"])

    def test_sandbox_predicate_blocks_flatpak_snap_and_flatpak_info(self):
        with patch.dict(os.environ, {"FLATPAK_ID": "org.example.App", "SNAP": ""}, clear=False), \
                patch("os.path.isfile", return_value=False):
            self.assertTrue(actions._sandbox_blocks_screenshot_substitution())
        with patch.dict(os.environ, {"FLATPAK_ID": "", "SNAP": "/snap/app/1"}, clear=False), \
                patch("os.path.isfile", return_value=False):
            self.assertTrue(actions._sandbox_blocks_screenshot_substitution())
        with patch.dict(os.environ, {"FLATPAK_ID": "", "SNAP": ""}, clear=False), \
                patch("os.path.isfile", side_effect=lambda path: path == "/.flatpak-info"):
            self.assertTrue(actions._sandbox_blocks_screenshot_substitution())
        with patch.dict(os.environ, {"FLATPAK_ID": "", "SNAP": ""}, clear=False), \
                patch("os.path.isfile", return_value=False):
            self.assertFalse(actions._sandbox_blocks_screenshot_substitution())

    def test_default_and_profile_screenshot_commands_follow_runtime_routing(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "missing-config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            self.assertFalse(actions.CONFIG_FILE.exists())
            with self._routing(installed={"spectacle"}, gi=True, desktop="GNOME", session="wayland"):
                defaults = actions.resolved_default_actions()
            self._assert_portal(defaults[4][2], "clipboard")
            self.assertFalse(actions.CONFIG_FILE.exists())

            with self._routing(installed={"spectacle"}, gi=True, desktop="KDE", session="wayland"):
                kde_defaults = actions.resolved_default_actions()
            self.assertEqual(kde_defaults[4][2], "spectacle")
            self.assertEqual(self._started_argv(kde_defaults[4][2]), ["spectacle"])

            with self._routing(installed=(), gi=True):
                unsaved = actions.resolved_default_actions()
            self._assert_portal(unsaved[4][2], "clipboard")
            self.assertFalse(actions.CONFIG_FILE.exists())

            with self._routing(installed={"flameshot"}, gi=False):
                flameshot_default = actions.resolved_default_actions()
            self.assertEqual(flameshot_default[4][2], "flameshot gui")

            profile = self._slices((("screenshot", "spectacle --region"),))
            profiles = {"hardware": {"org.kde.kwrite": {"slices": profile}}}
            actions.PROFILES_FILE.write_text(json.dumps(profiles))
            saved_profiles = actions.PROFILES_FILE.read_bytes()
            global_entries = (("screenshot", "flameshot gui"),)
            actions.CONFIG_FILE.write_text(json.dumps({
                "radial_menu": {"slices": self._slices(global_entries)},
            }))
            saved_config = actions.CONFIG_FILE.read_bytes()
            with self._routing(installed={"spectacle", "flameshot"}, gi=True, desktop="GNOME", session="wayland"):
                loaded = self._load(
                    global_entries,
                    active_app="org.kde.kwrite",
                    profiles=profiles,
                )
                self._assert_portal(loaded[0][2], "clipboard")
                with patch.object(actions, "ACTIVE_APP", ""):
                    global_loaded = actions.load_actions_from_config()
            self.assertEqual(global_loaded[0][2], "flameshot gui")
            self.assertEqual(actions.CONFIG_FILE.read_bytes(), saved_config)
            self.assertEqual(actions.PROFILES_FILE.read_bytes(), saved_profiles)

    def test_portal_actions_dispatch_their_own_helper(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, "CONFIG_FILE", Path(tmp) / "config.json"), \
                patch.object(actions, "PROFILES_FILE", Path(tmp) / "profiles.json"):
            entries = [("screenshot", "spectacle")]
            entries.extend(
                (action_id, f"juhradial-portal-screenshot --output {mode}")
                for action_id, mode in actions.PORTAL_SCREENSHOT_MODES.items()
            )
            with self._routing(installed=(), gi=True, desktop="GNOME"):
                loaded = self._load(entries)
            self._assert_portal(loaded[0][2], "clipboard")
            for action, mode in zip(loaded[1:4], actions.PORTAL_SCREENSHOT_MODES.values()):
                self._assert_portal(action[2], mode)
                with patch.object(actions.subprocess, "Popen") as popen:
                    self.assertTrue(actions.launch_configured_command(action[2]))
                argv = popen.call_args.args[0]
                self.assertEqual(argv[0], sys.executable)
                self.assertTrue(argv[1].endswith("portal_screenshot.py"))
                self.assertEqual(argv[2:], ["--output", mode])
                self.assertEqual(popen.call_count, 1)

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
        notes = []
        with patch.object(portal, "capture_png", return_value=(3, None)), \
                patch.object(portal, "deliver") as deliver, \
                patch.object(portal, "notify", side_effect=lambda summary, body: notes.append((summary, body))), \
                patch.object(portal.subprocess, "Popen") as popen:
            self.assertEqual(portal.run(["--output", "save"]), 3)
            deliver.assert_not_called()
        popen.assert_not_called()
        self.assertEqual(notes, [(
            "Screenshot portal unavailable",
            "This desktop does not offer the Screenshot portal.",
        )])

    def test_missing_pygobject_is_not_an_unavailable_portal(self):
        names = portal._notify_without_pygobject.__code__.co_names
        self.assertNotIn("Gio", names)
        self.assertNotIn("GLib", names)
        self.assertIn("run", names)
        stderr = io.StringIO()
        with patch.object(portal, "Gio", None), patch.object(portal, "GLib", None), \
                patch.object(portal.subprocess, "run") as run, \
                patch.object(portal.subprocess, "Popen") as popen, \
                redirect_stderr(stderr):
            results = [
                portal.run(["--output", mode]) for mode in ("clipboard", "save", "both")
            ]
        self.assertEqual(results, [1, 1, 1])
        self.assertEqual(run.call_count, 3)
        popen.assert_not_called()
        for call in run.call_args_list:
            argv = call.args[0]
            self.assertEqual(argv[0], "notify-send")
            self.assertIn(portal.PYGOBJECT_BODY, argv)
            self.assertNotIn("does not offer the Screenshot portal", " ".join(argv))
            self.assertFalse(any(part in argv for part in ("flameshot", "spectacle", "gnome-screenshot")))
        self.assertEqual(stderr.getvalue().count(portal.PYGOBJECT_BODY), 3)
        self.assertNotIn("does not offer the Screenshot portal", stderr.getvalue())

    def test_cancel_denial_timeout_and_failure_do_not_start_another_tool(self):
        # capture_png already remaps GNOME's Screenshot response 2 (no uri) to
        # PORTAL_CANCELLED (1). A raw code 2 here is still a failure path.
        for code, expect, quiet in ((1, 2, True), (2, 1, False), (4, 1, False), (5, 1, False)):
            notes = []
            with patch.object(portal, "capture_png", return_value=(code, None)), \
                    patch.object(portal, "notify", side_effect=lambda summary, body: notes.append((summary, body))), \
                    patch.object(portal, "deliver") as deliver, \
                    patch.object(portal.subprocess, "Popen") as popen, \
                    patch.object(portal.subprocess, "run") as run:
                self.assertEqual(portal.run(["--output", "both"]), expect)
            deliver.assert_not_called()
            popen.assert_not_called()
            run.assert_not_called()
            self.assertEqual(len(notes), 0 if quiet else 1)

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
