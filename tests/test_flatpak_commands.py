"""Restricted action routing must never grant host execution."""
import importlib.util
from pathlib import Path
import unittest

spec=importlib.util.spec_from_file_location('commands',Path(__file__).resolve().parents[1]/'packaging/flatpak-command.py')
commands=importlib.util.module_from_spec(spec);spec.loader.exec_module(commands)

class CommandsTest(unittest.TestCase):
 def test_command_stays_local(self):
  self.assertEqual(commands.plan("example 'two words'"),['example','two words'])
  self.assertEqual(commands.plan('echo one | cat',True),['sh','-c','echo one | cat'])
 def test_host_apps_explicitly_unavailable(self):
  for command in ['kwrite','kcalc',commands.CALCULATOR_PRESET]:
   with self.assertRaises(ValueError):commands.plan(command,True)
 def test_old_host_picker_actions_rejected(self):
  with self.assertRaises(ValueError):commands.plan('python3 /app/share/juhradial/settings-qt/bridge/host_applications.py launch org.example.App.desktop')
 def test_screenshot_and_files_use_portals(self):
  self.assertTrue(commands.plan('spectacle')[-1].endswith('/portal_screenshot.py'))
  self.assertTrue(commands.plan('dolphin')[-1].endswith('/portal_open_folder.py'))
 def test_volume_uses_private_input(self):
  self.assertEqual(commands.plan('pactl set-sink-mute @DEFAULT_SINK@ toggle'),['ydotool','key','113:1','113:0'])
 def test_lock_uses_scoped_session_interface(self):
  self.assertIn('org.freedesktop.ScreenSaver.Lock',commands.plan('loginctl lock-session'))
 def test_manifest_never_grants_host_execution(self):
  text=(Path(__file__).resolve().parents[1]/'packaging/org.juhlabs.JuhRadialMX.yaml').read_text()
  self.assertNotIn('--talk-name=org.freedesktop.Flatpak',text)
  self.assertNotIn('--socket=session-bus',text)
  self.assertNotIn('--filesystem=host',text)

if __name__=='__main__':unittest.main()
