"""Exercise FileManager1 wire protocol on an explicitly private session bus."""
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest
from gi.repository import Gio, GLib

XML = '''<node><interface name="org.freedesktop.FileManager1">
<method name="ShowFolders"><arg type="as" direction="in"/>
<arg type="s" direction="in"/></method></interface></node>'''
HELPER = Path(__file__).resolve().parents[1] / 'overlay/portal_open_folder.py'
NAME = 'org.freedesktop.FileManager1'


class FileManagerBusTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.environ.get('JUH_TEST_PRIVATE_BUS') != '1':
            raise unittest.SkipTest('Requires dbus-run-session and JUH_TEST_PRIVATE_BUS=1')
        cls.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        owner = cls.bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'NameHasOwner', GLib.Variant('(s)', (NAME,)),
            None, 0, 2000, None).unpack()[0]
        if owner:
            raise RuntimeError('Refusing to replace an existing file manager')
        cls.bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'RequestName', GLib.Variant('(su)', (NAME, 4)),
            None, 0, 2000, None)
        cls.registration = cls.bus.register_object('/org/freedesktop/FileManager1',
            Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0], cls.method, None, None)

    @staticmethod
    def method(bus, sender, path, interface, method, args, invocation):
        cls = FileManagerBusTest
        cls.received = args.unpack()
        if cls.error:
            invocation.return_dbus_error(cls.error, 'test response')
        else:
            invocation.return_value(GLib.Variant('()', ()))

    def test_success_unavailable_and_denial(self):
        for error, code in ((None, 0), ('org.freedesktop.DBus.Error.UnknownMethod', 3),
                            ('org.freedesktop.DBus.Error.AccessDenied', 1)):
            type(self).error = error
            env = dict(os.environ, DESKTOP_STARTUP_ID='test-startup')
            script = (
                'import sys; sys.path.insert(0, sys.argv[1]); import portal_open_folder as p; '
                + 'sys.exit(p.show_folder("file:///not-mounted/a%20b%23%C3%A9"))'
            )
            proc = subprocess.Popen([sys.executable, '-c', script, str(HELPER.parent)],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            deadline = time.monotonic() + 8
            while proc.poll() is None and time.monotonic() < deadline:
                while GLib.MainContext.default().pending():
                    GLib.MainContext.default().iteration(False)
                time.sleep(.005)
            if proc.poll() is None:
                proc.kill()
            out, err = proc.communicate(timeout=2)
            self.assertEqual(proc.returncode, code, err)
            self.assertEqual(self.received, (['file:///not-mounted/a%20b%23%C3%A9'], 'test-startup'))

    @classmethod
    def tearDownClass(cls):
        cls.bus.unregister_object(cls.registration)
        cls.bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'ReleaseName', GLib.Variant('(s)', (NAME,)),
            None, 0, 2000, None)


if __name__ == '__main__':
    unittest.main()
