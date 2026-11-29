"""Run the real supervisor with stub children on a private bus (no hardware)."""
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest

class LifecycleTest(unittest.TestCase):
 def test_duplicate_restart_and_shutdown(self):
  if os.environ.get('JUH_TEST_PRIVATE_BUS')!='1':self.skipTest('Needs dbus-run-session')
  with tempfile.TemporaryDirectory() as tmp:
   root=Path(tmp);app=root/'app';runtime=root/'runtime';runtime.mkdir()
   children=app/'share/juhradial';(children/'settings-qt').mkdir(parents=True)
   (app/'bin').mkdir()
   stub='''#!/usr/bin/python3
import os,pathlib,signal,socket,sys,time
name=pathlib.Path(sys.argv[0]).name
root=pathlib.Path(os.environ['JUH_STUB_STATE'])
(root/(name+'.pid')).write_text(str(os.getpid()))
if name=='ydotoold':
 s=socket.socket(socket.AF_UNIX,socket.SOCK_DGRAM)
 s.bind(next(a.split('=',1)[1] for a in sys.argv if a.startswith('--socket-path=')))
signal.signal(signal.SIGTERM,lambda *_:sys.exit(0))
while True:time.sleep(.05)
'''
   for path in (app/'bin/ydotoold',app/'bin/juhradiald',children/'juhradial-overlay.py',children/'settings-qt/main.py'):
    path.write_text(stub);path.chmod(0o755)
   source=(Path(__file__).resolve().parents[1]/'packaging/flatpak-launcher.py').read_text()
   source=source.replace("APP_ROOT = Path('/app')",f'APP_ROOT = Path({str(app)!r})')
   launcher=root/'launcher.py';launcher.write_text(source)
   env=dict(os.environ,FLATPAK_ID='org.example.JuhLifecycle',XDG_RUNTIME_DIR=str(runtime),XDG_CONFIG_HOME=str(root/'config'),JUH_STUB_STATE=str(root))
   def run(*args):return subprocess.run([sys.executable,str(launcher),*args],env=env,capture_output=True,text=True,timeout=5,check=True)
   def pid(name):
    path=root/(name+'.pid')
    return int(path.read_text()) if path.exists() else None
   def wait(check):
    deadline=time.monotonic()+5
    while time.monotonic()<deadline:
     if check():return
     time.sleep(.03)
    self.fail('Supervisor condition timed out')
   with (root/'supervisor.log').open('w') as log:
    supervisor=subprocess.Popen([sys.executable,str(launcher),'--background'],env=env,stdout=log,stderr=log)
    try:
     wait(lambda:pid('juhradiald') and pid('juhradial-overlay.py'))
     before=[pid('juhradiald'),pid('juhradial-overlay.py')]
     run('--background');self.assertEqual(before,[pid('juhradiald'),pid('juhradial-overlay.py')])
     run('--restart-daemon');wait(lambda:pid('juhradiald')!=before[0]);self.assertEqual(pid('juhradial-overlay.py'),before[1])
     run('--restart-overlay');wait(lambda:pid('juhradial-overlay.py')!=before[1])
     current=[pid(n) for n in ('ydotoold','juhradiald','juhradial-overlay.py')]
     run('--quit');self.assertEqual(supervisor.wait(timeout=5),0)
     self.assertFalse((runtime/'app/org.example.JuhLifecycle/supervisor.sock').exists())
     for child in current:
      with self.assertRaises(ProcessLookupError):os.kill(child,0)
    finally:
     if supervisor.poll() is None:supervisor.terminate();supervisor.wait(timeout=5)

if __name__=='__main__':unittest.main()
