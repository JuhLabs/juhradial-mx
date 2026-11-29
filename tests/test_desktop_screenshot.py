"""Portal-first routing must preserve custom commands and cancellation."""
from pathlib import Path
import shlex
import sys
import unittest
from unittest.mock import patch, Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'overlay'))
import overlay_actions as actions
import portal_screenshot as portal


class ScreenshotTest(unittest.TestCase):
    def test_builtin_prefers_portal_and_native_fallback(self):
        with patch('shutil.which', side_effect=lambda name: '/usr/bin/' + name):
            args = shlex.split(actions.resolve_screenshot_command('spectacle'))
        self.assertEqual(args[0], sys.executable)
        self.assertTrue(args[1].endswith('portal_screenshot.py'))
        self.assertEqual(args[2:], ['--fallback', 'spectacle'])

    def test_custom_commands_unchanged(self):
        for command in ['spectacle --region', '/opt/My Tools/capture', 'custom-shot --save foo', '']:
            self.assertEqual(actions.resolve_screenshot_command(command), command)

    def test_only_unavailable_portal_falls_back(self):
        for result in (0, 1, 3):
            with self.subTest(result=result), patch.object(portal, 'capture', return_value=result), patch.object(portal.subprocess, 'run', return_value=Mock(returncode=0)) as run:
                self.assertEqual(portal.main(['--fallback', 'capture', 'a b']), 1 if result == 1 else 0)
                self.assertEqual(run.call_count, int(result == 3))
                if result == 3:
                    self.assertEqual(run.call_args.args[0], ['capture', 'a b'])

    def test_missing_fallback_and_failed_launch(self):
        with patch.object(portal, 'capture', return_value=3):
            self.assertEqual(portal.main([]), 1)
            with patch.object(portal.subprocess, 'run', side_effect=FileNotFoundError):
                self.assertEqual(portal.main(['--fallback', 'missing']), 1)


if __name__ == '__main__':
    unittest.main()
