"""Desktop integration uses XDG search paths and default application handling."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'settings-qt'))
from bridge import backend
from bridge.i18n import xdg_home


class DesktopBackendTest(unittest.TestCase):
    def test_icon_search_order_and_absolute_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            user = base / 'user'
            system = base / 'system'
            for directory in (user, system):
                icon = directory / 'icons/hicolor/scalable/apps/example.svg'
                icon.parent.mkdir(parents=True)
                icon.write_text('<svg/>')
            with patch.dict(os.environ, XDG_DATA_HOME=str(user), XDG_DATA_DIRS='relative:' + str(system)):
                self.assertEqual(backend._xdg_icon_file('example'), str(user / 'icons/hicolor/scalable/apps/example.svg'))
                (user / 'icons/hicolor/scalable/apps/example.svg').unlink()
                self.assertEqual(backend._xdg_icon_file('example'), str(system / 'icons/hicolor/scalable/apps/example.svg'))

    def test_invalid_qt_xdg_config_uses_existing_default(self):
        for value in ('', 'relative'):
            with patch.dict(os.environ, XDG_CONFIG_HOME=value, XDG_CACHE_HOME=value):
                self.assertEqual(xdg_home('XDG_CONFIG_HOME', '.config'), Path.home() / '.config')
                self.assertEqual(xdg_home('XDG_CACHE_HOME', '.cache'), Path.home() / '.cache')
        root = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as home:
            for value in ('', 'relative', home + '/custom'):
                env = dict(os.environ, HOME=home, PYTHONPATH=str(root / 'settings-qt'))
                env.pop('XDG_CONFIG_HOME', None)
                env.pop('XDG_CACHE_HOME', None)
                if value:
                    env['XDG_CONFIG_HOME'] = value
                    env['XDG_CACHE_HOME'] = value
                script = (
                    'import json; from bridge.theme import _XDG_CONFIG, _XDG_CACHE; '
                    + 'print(json.dumps([str(_XDG_CONFIG), str(_XDG_CACHE)]))'
                )
                out = subprocess.check_output([sys.executable, '-c', script],
                    env=env, text=True)
                config, cache = json.loads(out)
                base_config = value if value and Path(value).is_absolute() else home + '/.config'
                base_cache = value if value and Path(value).is_absolute() else home + '/.cache'
                self.assertEqual(config, base_config)
                self.assertEqual(cache, base_cache)

    def test_folder_open_is_encoded_and_failure_reported(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / 'plugins # and spaces'
            instance = Mock()
            for success in (True, False):
                instance.reset_mock()
                with patch.object(backend, 'PLUGINS_DIR', folder), patch.object(backend, 'QDesktopServicesOpen', return_value=success) as open_url:
                    backend.Backend.openPluginsFolder(instance)
                    self.assertEqual(open_url.call_args.args[0].toLocalFile(), str(folder))
                    self.assertEqual(instance.notify.call_count, int(not success))


if __name__ == '__main__':
    unittest.main()
