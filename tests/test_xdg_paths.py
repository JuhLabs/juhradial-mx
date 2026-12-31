"""Validate paths in isolated interpreters, without reading user configuration."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class XdgPathsTest(unittest.TestCase):
    def test_default_empty_relative_and_absolute(self):
        with tempfile.TemporaryDirectory() as home:
            for value in (None, '', 'relative', home + '/custom'):
                with self.subTest(value=value):
                    env = dict(os.environ, HOME=home, PYTHONPATH=str(ROOT / 'overlay'))
                    for key in ('XDG_CONFIG_HOME', 'XDG_DATA_HOME'):
                        env.pop(key, None)
                        if value is not None:
                            env[key] = value
                    out = subprocess.check_output([sys.executable, '-c',
                        'import config_paths as p,json; print(json.dumps([str(p.CONFIG_DIR),str(p.DATA_DIR)]))'], env=env, text=True)
                    config, data = json.loads(out)
                    base = value if value and Path(value).is_absolute() else None
                    self.assertEqual(config, str(Path(base or home + '/.config') / 'juhradial'))
                    self.assertEqual(data, str(Path(base or home + '/.local/share') / 'juhradialmx'))
                    self.assertEqual(list(Path(home).iterdir()), [])


if __name__ == '__main__':
    unittest.main()
