"""Exercise packaged media and lock actions on a PRIVATE session bus only."""
import os
import subprocess
import time
import unittest
from gi.repository import Gio,GLib

PLAYER_XML='''<node><interface name="org.mpris.MediaPlayer2.Player">
<method name="PlayPause"/><method name="Next"/><method name="Previous"/>
<property name="PlaybackStatus" type="s" access="read"/>
<property name="CanControl" type="b" access="read"/>
<property name="CanPlay" type="b" access="read"/>
<property name="CanPause" type="b" access="read"/>
<property name="CanGoNext" type="b" access="read"/>
<property name="CanGoPrevious" type="b" access="read"/>
</interface></node>'''
LOCK_XML='<node><interface name="org.freedesktop.ScreenSaver"><method name="Lock"/></interface></node>'

class DesktopBusTest(unittest.TestCase):
 @classmethod
 def setUpClass(cls):
  if os.environ.get('JUH_TEST_PRIVATE_BUS')!='1':raise unittest.SkipTest('Requires explicit private test bus')
  cls.bus=Gio.bus_get_sync(Gio.BusType.SESSION,None);cls.calls=[];cls.reg=[]
  for name,path,xml in [('org.mpris.MediaPlayer2.JuhRadialTest','/org/mpris/MediaPlayer2',PLAYER_XML),('org.freedesktop.ScreenSaver','/ScreenSaver',LOCK_XML)]:
   owner=cls.bus.call_sync('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','NameHasOwner',GLib.Variant('(s)',(name,)),GLib.VariantType.new('(b)'),0,2000,None).unpack()[0]
   if owner:raise RuntimeError('Refusing to replace existing desktop service')
   cls.bus.call_sync('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName',GLib.Variant('(su)',(name,4)),None,0,2000,None)
   info=Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0]
   cls.reg.append(cls.bus.register_object(path,info,cls.method,cls.prop,None))
 @staticmethod
 def method(bus,sender,path,interface,method,args,invocation):
  DesktopBusTest.calls.append(method);invocation.return_value(None)
 @staticmethod
 def prop(bus,sender,path,interface,name):
  return GLib.Variant('s','Playing') if name=='PlaybackStatus' else GLib.Variant('b',True)
 def action(self,command):
  proc=subprocess.Popen(['/app/bin/juhradial-run-command','--exec',command],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
  deadline=time.monotonic()+6
  while proc.poll() is None and time.monotonic()<deadline:
   while GLib.MainContext.default().pending():GLib.MainContext.default().iteration(False)
   time.sleep(.005)
  if proc.poll() is None:proc.kill()
  stdout,stderr=proc.communicate(timeout=2)
  self.assertEqual(proc.returncode,0,stderr)
 def test_media_actions(self):
  for command,method in [('play-pause','PlayPause'),('next','Next'),('previous','Previous')]:
   self.calls.clear();self.action('playerctl '+command);self.assertIn(method,self.calls)
 def test_lock_action(self):
  self.calls.clear();self.action('loginctl lock-session');self.assertIn('Lock',self.calls)
 @classmethod
 def tearDownClass(cls):
  for reg in cls.reg:cls.bus.unregister_object(reg)

if __name__=='__main__':unittest.main()
