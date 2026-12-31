"""Portal failures stay failures. User cancellation stays quiet.

The desktop portal is not contacted. A stand-in session bus returns portal
responses or D-Bus errors, and clipboard persistence uses JUH_CLIPBOARD_SINK.
"""
import io
import sys
from contextlib import redirect_stderr
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "overlay"))
import portal_screenshot as portal

PNG = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489"
    "0000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082"
)


class PortalBus:
    """Enough of a session bus for call_request, without a desktop portal."""

    def __init__(self, screenshot=0, save=1, error=None, uri="", save_uri=""):
        self.screenshot = screenshot
        self.save = save
        self.error = error
        self.uri = uri
        self.save_uri = save_uri
        self.callback = None
        self.methods = []

    def get_unique_name(self):
        return ":1.42"

    def signal_subscribe(self, *_args):
        self.callback = _args[6]
        return 7

    def signal_unsubscribe(self, *_args):
        return None

    def call(self, *_args, **_kwargs):
        return None

    def call_sync(self, _name, _path, _interface, method, params, *_rest, **_kwargs):
        self.methods.append(method)
        if method == "Notify":
            return portal.GLib.Variant("(u)", (1,))
        if self.error is not None and method == "Screenshot":
            raise self.error
        if method == "Screenshot":
            response = self.screenshot
            results = {"uri": portal.GLib.Variant("s", self.uri)} if response == 0 else {}
        elif method == "SaveFile":
            response = self.save
            results = {"uris": portal.GLib.Variant("as", [self.save_uri])} if response == 0 and self.save_uri else {}
        else:
            raise AssertionError(method)
        options = params.unpack()[-1]
        request = "/org/freedesktop/portal/desktop/request/1_42/" + options["handle_token"]

        def respond():
            self.callback(None, None, None, None, None, portal.GLib.Variant("(ua{sv})", (response, results)))
            return False

        portal.GLib.idle_add(respond)
        return portal.GLib.Variant("(o)", (request,))


class ClassificationTest(unittest.TestCase):
    def setUp(self):
        if portal.Gio is None or portal.GLib is None:
            self.skipTest("GIO is not installed")

    def _dbus_error(self, name, message):
        return portal.Gio.DBusError.new_for_dbus_error(name, message)

    def _run(self, bus, mode, sink=None):
        notes = []
        real_notify = portal.notify

        def spy(summary, body):
            notes.append((summary, body))
            return real_notify(summary, body)

        launched = []
        real_popen = portal.subprocess.Popen

        def spy_popen(*args, **kwargs):
            launched.append(list(args[0]))
            return real_popen(*args, **kwargs)

        updates = {}
        if sink is not None:
            updates["JUH_CLIPBOARD_SINK"] = str(sink)
        stderr = io.StringIO()
        with patch.object(portal.Gio, "bus_get_sync", return_value=bus), \
                patch.object(portal, "notify", side_effect=spy), \
                patch.object(portal.subprocess, "Popen", side_effect=spy_popen), \
                patch.dict(portal.os.environ, updates, clear=False), \
                redirect_stderr(stderr):
            if sink is None:
                portal.os.environ.pop("JUH_CLIPBOARD_SINK", None)
            code = portal.run(["--output", mode])
        captures = bus.methods.count("Screenshot")
        tools = [argv for argv in launched if "--serve-clipboard" not in argv]
        return code, notes, captures, tools, stderr.getvalue()

    def test_generic_dbus_failure_notifies_once_and_does_not_fall_back(self):
        self.assertEqual(portal._classify("org.freedesktop.DBus.Error.Failed"), portal.PORTAL_FAILED)
        self.assertNotEqual(portal._classify(""), portal.PORTAL_CANCELLED)
        self.assertEqual(portal._classify("org.freedesktop.portal.Error.NotAllowed"), 4)
        bus = PortalBus(error=self._dbus_error(
            "org.freedesktop.DBus.Error.Failed", "portal exploded"))
        code, notes, captures, tools, err = self._run(bus, "both")
        self.assertEqual(code, 1)
        self.assertEqual(captures, 1)
        self.assertEqual(tools, [])
        self.assertEqual(notes, [("Screenshot failed", "The screenshot portal did not return an image.")])
        self.assertIn("portal exploded", err)
        self.assertNotIn("spectacle", err)
        self.assertNotIn("flameshot", err)

    def test_cancel_is_quiet_and_denial_notifies_without_another_capture(self):
        bus = PortalBus(screenshot=portal.PORTAL_CANCELLED)
        code, notes, captures, tools, err = self._run(bus, "clipboard")
        self.assertEqual(code, 2)
        self.assertEqual(notes, [])
        self.assertEqual(captures, 1)
        self.assertEqual(tools, [])
        self.assertNotIn("Screenshot failed", err)

        denied = PortalBus(error=self._dbus_error(
            "org.freedesktop.portal.Error.NotAllowed", "no"))
        code, notes, captures, tools, err = self._run(denied, "save")
        self.assertEqual(code, 1)
        self.assertEqual(notes, [(
            "Screenshot permission denied",
            "The desktop refused the screenshot request.",
        )])
        self.assertEqual(captures, 1)
        self.assertEqual(tools, [])
        self.assertIn("NotAllowed", err)

    def test_savefile_success_cancel_and_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "source.png"
            source.write_bytes(PNG)
            destination = Path(tmp) / "out.png"
            success = PortalBus(
                screenshot=portal.PORTAL_SUCCESS,
                save=portal.PORTAL_SUCCESS,
                uri=source.as_uri(),
                save_uri=destination.as_uri(),
            )
            code, notes, captures, tools, _err = self._run(success, "save")
            self.assertEqual(code, 0)
            self.assertEqual(captures, 1)
            self.assertEqual(tools, [])
            self.assertEqual(notes, [(
                "Screenshot saved",
                "The image was written to the selected file.",
            )])
            self.assertEqual(destination.read_bytes(), PNG)

            dismissed = PortalBus(
                screenshot=portal.PORTAL_SUCCESS,
                save=portal.PORTAL_CANCELLED,
                uri=source.as_uri(),
            )
            missing = Path(tmp) / "not-written.png"
            code, notes, captures, tools, err = self._run(dismissed, "save")
            self.assertEqual(code, 2)
            self.assertEqual(notes, [])
            self.assertEqual(captures, 1)
            self.assertEqual(tools, [])
            self.assertFalse(missing.exists())
            self.assertNotIn("Screenshot saved", err)

            failed = PortalBus(
                screenshot=portal.PORTAL_SUCCESS,
                save=portal.PORTAL_FAILED,
                uri=source.as_uri(),
            )
            code, notes, captures, tools, err = self._run(failed, "save")
            self.assertEqual(code, 1)
            self.assertEqual(notes, [(
                "Could not save screenshot",
                "The image was not written.",
            )])
            self.assertEqual(captures, 1)
            self.assertEqual(tools, [])
            self.assertIn("portal response 2", err)
            self.assertNotIn("Screenshot saved", err)

    def test_clipboard_and_save_keeps_one_copy_when_save_is_cancelled_or_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "source.png"
            source.write_bytes(PNG)
            for save_response, body in (
                (portal.PORTAL_CANCELLED, "Saving was cancelled. The image remains on the clipboard."),
                (portal.PORTAL_FAILED, "The image could not be saved. It remains on the clipboard."),
            ):
                sink = Path(tmp) / f"clip-{save_response}.png"
                if sink.exists():
                    sink.unlink()
                bus = PortalBus(
                    screenshot=portal.PORTAL_SUCCESS,
                    save=save_response,
                    uri=source.as_uri(),
                )
                code, notes, captures, tools, _err = self._run(bus, "both", sink)
                self.assertEqual(code, 0, save_response)
                self.assertEqual(captures, 1, save_response)
                self.assertEqual(tools, [], save_response)
                self.assertEqual(sink.read_bytes(), PNG)
                self.assertEqual(notes, [("Screenshot copied", body)], save_response)
                self.assertNotIn("copied and saved", notes[0][0].lower())
                self.assertFalse((Path(tmp) / "saved-by-accident.png").exists())
