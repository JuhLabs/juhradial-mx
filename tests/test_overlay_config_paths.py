"""Regression: overlay reads XDG config, including edits and app profiles.

Run with the packaged Python dependencies available (Qt and GI).
"""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'overlay'))


class OverlayConfigTest(unittest.TestCase):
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
                self.addCleanup(patch.stopall)
                patch.object(overlay_actions, 'CONFIG_FILE', path).start()
                patch.object(overlay_actions, 'PROFILES_FILE', directory / 'profiles.json').start()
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


if __name__ == '__main__':
    unittest.main()
