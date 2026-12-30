"""Flow state and GUI approvals must share XDG paths in the Flatpak."""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'overlay'))

class FlowPathsTest(unittest.TestCase):
 @unittest.skipUnless(os.environ.get('JUH_ISOLATED')=='1','runs in a fresh interpreter, see test_in_fresh_interpreter')
 def test_state_and_live_clipboard_setting_use_xdg(self):
  with tempfile.TemporaryDirectory() as tmp:
   os.environ['XDG_CONFIG_HOME']=str(Path(tmp)/'config')
   os.environ['XDG_DATA_HOME']=str(Path(tmp)/'data')
   from flow.constants import FLOW_KEYS_DIR,TOKENS_FILE,LINKED_COMPUTERS_FILE
   from flow.trust import TrustStore,TRUSTED
   from flow.clipboard import sharing_enabled
   directory=Path(tmp)/'config/juhradial';directory.mkdir(parents=True)
   self.assertEqual(FLOW_KEYS_DIR,directory/'flow_keys')
   self.assertEqual(TOKENS_FILE,Path(tmp)/'data/juhradialmx/flow_tokens.json')
   self.assertEqual(LINKED_COMPUTERS_FILE.parent,TOKENS_FILE.parent)
   store=TrustStore()
   self.assertEqual(store.path,directory/'flow_trusted.json')
   # Mimic the Qt GUI writing approval and clipboard policy.
   store.path.write_text(json.dumps({'trusted':{'test-fingerprint':{'hostname':'test-peer'}}}))
   self.assertEqual(store.state('test-fingerprint'),TRUSTED)
   config=directory/'config.json'
   config.write_text(json.dumps({'flow':{'share_clipboard':False}}))
   self.assertFalse(sharing_enabled())
   config.write_text(json.dumps({'flow':{'share_clipboard':True}}))
   self.assertTrue(sharing_enabled())

def test_in_fresh_interpreter():
 # The paths are read when the modules are first imported, and the rest of the
 # suite has imported them already. A new process sees the XDG variables set here.
 import subprocess
 result=subprocess.run([sys.executable,__file__],env=dict(os.environ,JUH_ISOLATED='1'),capture_output=True,text=True,timeout=120)
 assert result.returncode==0,result.stdout+result.stderr

if __name__=='__main__':unittest.main()
