"""Exercise the real screenshot helper on an explicitly private session bus."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from gi.repository import Gio, GLib

PNG = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489"
    "0000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082"
)

XML = '''<node><interface name="org.freedesktop.portal.Screenshot">
<method name="Screenshot"><arg type="s" direction="in"/>
<arg type="a{sv}" direction="in"/><arg type="o" direction="out"/>
</method></interface></node>'''
HELPER = Path(__file__).resolve().parents[1] / 'overlay/portal_screenshot.py'


class ScreenshotPortalTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.environ.get('JUH_TEST_PRIVATE_BUS') != '1':
            raise unittest.SkipTest('Requires dbus-run-session and JUH_TEST_PRIVATE_BUS=1')
        cls.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        owner = cls.bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'NameHasOwner', GLib.Variant('(s)', ('org.freedesktop.portal.Desktop',)),
            None, 0, 2000, None).unpack()[0]
        if owner:
            raise RuntimeError('Refusing to replace an existing desktop portal')
        cls.bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'RequestName', GLib.Variant('(su)', ('org.freedesktop.portal.Desktop', 4)),
            None, 0, 2000, None)
        cls.directory = tempfile.TemporaryDirectory()
        cls.png_path = Path(cls.directory.name) / "shot.png"
        cls.png_path.write_bytes(PNG)
        cls.uri = cls.png_path.as_uri()
        cls.registration = cls.bus.register_object('/org/freedesktop/portal/desktop',
            Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0], cls.method, None, None)

    @staticmethod
    def method(bus, sender, path, interface, method, args, invocation):
        cls = ScreenshotPortalTest
        if cls.error:
            invocation.return_dbus_error(cls.error, 'test response')
            return
        options = args.unpack()[-1]
        request = '/org/freedesktop/portal/desktop/request/' + sender[1:].replace('.', '_') + '/' + options['handle_token']
        if cls.alternate:
            request += '_alternate'
        invocation.return_value(GLib.Variant('(o)', (request,)))
        def respond():
            bus.emit_signal(sender, request, 'org.freedesktop.portal.Request', 'Response',
                GLib.Variant('(ua{sv})', (cls.status, {'uri': GLib.Variant('s', cls.uri)})))
            return False
        if cls.alternate:
            GLib.timeout_add(40, respond)
        else:
            respond()  # Exercise a response sent immediately after the method reply.

    def setUp(self):
        type(self).error = None
        type(self).alternate = False
        type(self).status = 0
        self.sink = Path(type(self).directory.name) / "clipboard.png"
        if self.sink.exists():
            self.sink.unlink()

    def run_helper(self, mode="clipboard"):
        env = dict(os.environ, JUH_CLIPBOARD_SINK=str(self.sink))
        proc = subprocess.Popen([sys.executable, str(HELPER), "--output", mode],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True, env=env)
        deadline = time.monotonic() + 8
        while proc.poll() is None and time.monotonic() < deadline:
            while GLib.MainContext.default().pending():
                GLib.MainContext.default().iteration(False)
            time.sleep(.005)
        if proc.poll() is None:
            proc.kill()
        out, err = proc.communicate(timeout=2)
        return proc.returncode, out, err

    def test_success_and_alternate_handle(self):
        for alternate in (False, True):
            type(self).alternate = alternate
            if self.sink.exists():
                self.sink.unlink()
            code, out, err = self.run_helper()
            self.assertEqual(code, 0, err)
            self.assertEqual(self.sink.read_bytes(), PNG)
            self.assertNotIn("FALLBACK", out)

    def test_cancel_and_failure_do_not_copy(self):
        type(self).status = 1
        code, out, err = self.run_helper()
        self.assertEqual(code, 2, err)
        self.assertNotIn("Screenshot failed", err)
        self.assertNotIn("FALLBACK", out)
        self.assertFalse(self.sink.exists())
        type(self).status = 2
        code, out, err = self.run_helper()
        self.assertEqual(code, 2, err)
        self.assertNotIn("Screenshot failed", err)
        self.assertNotIn("portal response 2", err)
        self.assertNotIn("FALLBACK", out)
        self.assertFalse(self.sink.exists())

    def test_generic_dbus_error_notifies_and_does_not_copy(self):
        type(self).error = "org.freedesktop.DBus.Error.Failed"
        code, out, err = self.run_helper()
        self.assertEqual(code, 1, err)
        self.assertIn("Screenshot failed", err)
        self.assertIn("org.freedesktop.DBus.Error.Failed", err)
        self.assertNotIn("FALLBACK", out)
        self.assertFalse(self.sink.exists())

    def test_unavailable_and_denied_do_not_launch_another_tool(self):
        for name, expected in (
            ("org.freedesktop.DBus.Error.UnknownMethod", 3),
            ("org.freedesktop.portal.Error.NotAllowed", 1),
        ):
            type(self).error = name
            code, out, err = self.run_helper()
            self.assertEqual(code, expected, err)
            self.assertNotIn("FALLBACK", out)
            self.assertFalse(self.sink.exists())

    @classmethod
    def tearDownClass(cls):
        cls.bus.unregister_object(cls.registration)
        cls.directory.cleanup()


if __name__ == '__main__':
    unittest.main()
