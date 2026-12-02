"""Regression: overlay reads XDG config, including edits and app profiles.

Run with the packaged Python dependencies available (Qt and GI).
"""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'overlay'))


class OverlayConfigTest(unittest.TestCase):
    @unittest.skipUnless(os.environ.get('JUH_ISOLATED') == '1', 'runs in a fresh interpreter, see test_in_fresh_interpreter')
    def test_xdg_configuration_and_atomic_edits(self):
        with tempfile.TemporaryDirectory() as tmp:
            old = os.environ.get('XDG_CONFIG_HOME')
            os.environ['XDG_CONFIG_HOME'] = tmp
            try:
                directory = Path(tmp) / 'juhradial'
                directory.mkdir()
                path = directory / 'config.json'
                def save(label):
                    slices = [dict(label=label, type='exec', command='true', icon='application-x-executable-symbolic') for _ in range(8)]
                    staged = directory / 'config.tmp'
                    staged.write_text(json.dumps({'radial_menu': {'slices': slices}, 'radial': {'minimal_mode': True}}))
                    staged.replace(path)
                    return slices
                slices = save('First saved action')
                import overlay_actions
                self.assertEqual(overlay_actions.load_actions_from_config()[0][0], 'First saved action')
                save('Edited action')
                self.assertEqual(overlay_actions.load_actions_from_config()[0][0], 'Edited action')
                (directory / 'profiles.json').write_text(json.dumps({'hardware': {'example': {'slices': slices}}}))
                self.assertEqual(overlay_actions.app_slices('example'), slices)
                self.assertTrue(overlay_actions.load_minimal_mode())
            finally:
                if old is None:
                    os.environ.pop('XDG_CONFIG_HOME', None)
                else:
                    os.environ['XDG_CONFIG_HOME'] = old


def test_in_fresh_interpreter():
    # overlay_actions reads its config path when first imported, and the rest of
    # the suite has imported it already; a new process sees the XDG variable set here.
    import subprocess
    result = subprocess.run([sys.executable, __file__], env=dict(os.environ, JUH_ISOLATED='1'),
                            capture_output=True, text=True, timeout=120)
    assert result.returncode == 0, result.stdout + result.stderr


if __name__ == '__main__':
    unittest.main()
