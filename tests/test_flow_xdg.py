"""Flow state and GUI approvals must share XDG paths across the application."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class FlowPathsTest(unittest.TestCase):
    def test_state_and_live_clipboard_setting_use_xdg(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / 'config'
            data = Path(tmp) / 'data'
            env = dict(os.environ, XDG_CONFIG_HOME=str(config), XDG_DATA_HOME=str(data),
                       PYTHONPATH=str(Path(__file__).resolve().parents[1] / 'overlay'))
            subprocess.run([sys.executable, '-c', '''
import json, os
from pathlib import Path
from flow.constants import FLOW_KEYS_DIR, TOKENS_FILE, LINKED_COMPUTERS_FILE
from flow.trust import TrustStore, TRUSTED
from flow.clipboard import sharing_enabled
config = Path(os.environ['XDG_CONFIG_HOME']) / 'juhradial'
data = Path(os.environ['XDG_DATA_HOME']) / 'juhradialmx'
assert FLOW_KEYS_DIR == config / 'flow_keys'
assert TOKENS_FILE == data / 'flow_tokens.json'
assert LINKED_COMPUTERS_FILE.parent == data
config.mkdir(parents=True)
store = TrustStore()
assert store.path == config / 'flow_trusted.json'
store.path.write_text(json.dumps({'trusted': {'test': {'hostname': 'peer'}}}))
assert store.state('test') == TRUSTED
for enabled in (False, True):
    (config / 'config.json').write_text(json.dumps({'flow': {'share_clipboard': enabled}}))
    assert sharing_enabled() == enabled
'''], env=env, check=True)


if __name__ == '__main__':
    unittest.main()
