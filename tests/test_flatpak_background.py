"""Real D-Bus wire tests, using a fake portal on an isolated session bus.

Run with the packaged Python dependencies:
  dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_background.py
No requests reach the user's desktop or change their login settings.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

try:
    import gi
    gi.require_version('Gio', '2.0')
    from gi.repository import Gio, GLib
except ImportError:
    raise unittest.SkipTest("Requires PyGObject")

ROOT = Path(__file__).resolve().parents[1]
HELPER = ROOT / 'settings-qt/bridge/background_portal.py'
XML = '''<node><interface name="org.freedesktop.portal.Background">
<method name="RequestBackground"><arg type="s" direction="in"/>
<arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
</interface></node>'''


class BackgroundTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.environ.get("JUH_TEST_PRIVATE_BUS") != "1":
            raise unittest.SkipTest("Requires an explicitly isolated test bus")
        cls.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        reply = cls.bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
                          'org.freedesktop.DBus', 'RequestName',
                          GLib.Variant('(su)', ('org.freedesktop.portal.Desktop', 4)),
                          None, Gio.DBusCallFlags.NONE, 3000, None)
        if reply.unpack() != (1,):
            raise unittest.SkipTest("A real portal already owns this bus")
        cls.node = Gio.DBusNodeInfo.new_for_xml(XML)
        cls.registration = cls.bus.register_object('/org/freedesktop/portal/desktop',
                                                   cls.node.interfaces[0], cls.handle, None, None)

    @classmethod
    def handle(cls, bus, sender, path, interface, method, parameters, invocation):
        parent, options = parameters.unpack()
        cls.options = options
        if cls.mode == 'error':
            invocation.return_dbus_error('org.freedesktop.portal.Error.NotAllowed', 'Not allowed')
            return
        request = path + '/request/' + sender[1:].replace('.', '_') + '/' + options['handle_token']
        if cls.mode == 'cancel':
            code, results = 1, {}
        elif cls.mode == 'malformed':
            code, results = 0, {}
        else:
            code = 0
            accepted = options['autostart'] if cls.mode == 'success' else False
            results = {'autostart': GLib.Variant('b', accepted), 'background': GLib.Variant('b', True)}
        # Deliberately send Response before returning the request handle.
        bus.emit_signal(sender, request, 'org.freedesktop.portal.Request', 'Response',
                        GLib.Variant('(ua{sv})', (code, results)))
        invocation.return_value(GLib.Variant('(o)', (request,)))

    def run_helper(self, enabled, mode='success'):
        import json, time
        type(self).mode = mode
        child = subprocess.Popen([sys.executable, str(HELPER), 'enable' if enabled else 'disable'],
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        deadline = time.monotonic() + 10
        context = GLib.MainContext.default()
        while child.poll() is None and time.monotonic() < deadline:
            while context.pending():
                context.iteration(False)
            time.sleep(.005)
        if child.poll() is None:
            child.kill()
            child.wait()
            self.fail('Portal helper did not complete')
        output, error = child.communicate()
        self.assertEqual(error, '')
        return child.returncode, json.loads(output)

    def test_enable_and_disable_and_commandline(self):
        for enabled in (True, False):
            code, result = self.run_helper(enabled)
            self.assertEqual(code, 0)
            self.assertEqual(result['autostart'], enabled)
            self.assertEqual(self.options['commandline'], ['juhradial-mx', '--background'])
            self.assertFalse(self.options['dbus-activatable'])

    def test_denial_is_not_reported_as_enabled(self):
        code, result = self.run_helper(True, 'deny')
        self.assertEqual(code, 0)
        self.assertFalse(result['autostart'])

    def test_cancel_and_portal_errors(self):
        for mode in ('cancel', 'error', 'malformed'):
            code, result = self.run_helper(True, mode)
            self.assertEqual(code, 1)
            self.assertIn('error', result)
            self.assertNotIn('autostart', result)

    def test_backend_persists_only_confirmed_results(self):
        import time
        try:
            from PyQt6.QtCore import QCoreApplication, QObject
        except ImportError:
            return self.skipTest("Requires PyQt6")
        app = QCoreApplication.instance() or QCoreApplication([])
        with tempfile.TemporaryDirectory() as temp:
            os.environ['XDG_CONFIG_HOME'] = temp
            os.environ['FLATPAK_ID'] = 'org.juhlabs.JuhRadialMX'
            sys.path.insert(0, str(ROOT / 'settings-qt'))
            from bridge.backend import Backend, DEFAULT_CONFIG
            # Avoid unrelated hardware timers: build the real backend object without
            # running its constructor, with only the QObject base initialised, and
            # replace the config accessors on the instance (no subclass).
            backend = Backend.__new__(Backend)
            QObject.__init__(backend)
            backend.saved = {'app.start_at_login': False}

            def get(key, default=None):
                return backend.saved.get(key, default)

            def set_local(key, value):
                backend.saved[key] = value
                backend.configChanged.emit()

            backend.get = get
            backend.setLocal = set_local
            self.assertFalse(DEFAULT_CONFIG['app']['start_at_login'])
            for enabled, mode, expected in ((True, 'success', True), (False, 'cancel', True),
                                             (False, 'success', False), (True, 'deny', False)):
                type(self).mode = mode
                backend.setStartAtLogin(enabled)
                self.assertTrue(backend.autostartPending)
                old_process = backend._autostart_process
                backend.setStartAtLogin(not enabled)
                self.assertIs(backend._autostart_process, old_process)
                deadline = time.monotonic() + 10
                while backend.autostartPending and time.monotonic() < deadline:
                    app.processEvents()
                    while GLib.MainContext.default().pending():
                        GLib.MainContext.default().iteration(False)
                    time.sleep(.005)
                self.assertFalse(backend.autostartPending)
                self.assertEqual(backend.saved['app.start_at_login'], expected)
            self.assertFalse((Path(temp) / 'autostart').exists())


if __name__ == '__main__':
    unittest.main(verbosity=2)
