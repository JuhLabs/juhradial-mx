"""Exercise the real screenshot helper on an explicitly private session bus."""
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest
from gi.repository import Gio, GLib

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
                GLib.Variant('(ua{sv})', (cls.status, {'uri': GLib.Variant('s', 'file:///tmp/test.png')})))
            return False
        if cls.alternate:
            GLib.timeout_add(40, respond)
        else:
            respond()  # Exercise a response sent immediately after the method reply.

    def setUp(self):
        type(self).error = None
        type(self).alternate = False
        type(self).status = 0

    def run_helper(self):
        proc = subprocess.Popen([sys.executable, str(HELPER), '--fallback', sys.executable,
                                 '-c', 'print("FALLBACK")'], stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)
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
            code, out, err = self.run_helper()
            self.assertEqual(code, 0, err)
            self.assertEqual(out.strip(), 'file:///tmp/test.png')

    def test_cancel_and_failure_do_not_fall_back(self):
        for status in (1, 2):
            type(self).status = status
            code, out, err = self.run_helper()
            self.assertEqual(code, 0 if status == 1 else 1, err)
            self.assertEqual(out, '')

    def test_unavailable_falls_back_but_denied_does_not(self):
        for name in ('org.freedesktop.DBus.Error.UnknownMethod', 'org.freedesktop.portal.Error.NotAllowed'):
            type(self).error = name
            code, out, err = self.run_helper()
            missing = name.endswith('UnknownMethod')
            self.assertEqual(code, 0 if missing else 1, err)
            self.assertEqual(out.strip(), 'FALLBACK' if missing else '')

    @classmethod
    def tearDownClass(cls):
        cls.bus.unregister_object(cls.registration)


if __name__ == '__main__':
    unittest.main()
