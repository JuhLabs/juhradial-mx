"""Files opens a file manager, preserves custom actions and respects denials."""
import json
import os
from pathlib import Path
import shlex
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'overlay'))
import overlay_actions as actions
import portal_open_folder as folders


class FileManagerTest(unittest.TestCase):
    def test_presets_and_custom_commands(self):
        with patch('shutil.which', return_value='/usr/bin/dolphin'):
            for command in ('dolphin', 'nautilus', 'cosmic-files'):
                self.assertEqual(actions.resolve_file_manager_command(command), command)
        with patch('shutil.which', return_value=None):
            for command in ('dolphin', 'nautilus', 'cosmic-files'):
                argv = shlex.split(actions.resolve_file_manager_command(command))
                self.assertEqual(argv[0], sys.executable)
                self.assertTrue(argv[1].endswith('portal_open_folder.py'))
                self.assertEqual(argv[2:4], ['--fallback', command])
        argv = shlex.split(actions.resolve_file_manager_command('xdg-open ~'))
        self.assertEqual(argv[0], sys.executable)
        self.assertTrue(argv[1].endswith('portal_open_folder.py'))
        self.assertEqual(argv[2:], [])
        for command in ('dolphin --new-window', 'nautilus /tmp', '/opt/My Files', 'my-files', ''):
            self.assertEqual(actions.resolve_file_manager_command(command), command)

    def test_config_profiles_and_missing_config(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(actions, 'CONFIG_FILE', Path(tmp) / 'config.json'), \
                patch.object(actions, 'PROFILES_FILE', Path(tmp) / 'profiles.json'), \
                patch.object(actions, 'ACTIVE_APP', ''):
            for config in (None, {}, {'radial_menu': {'slices': []}}):
                if config is not None:
                    actions.CONFIG_FILE.write_text(json.dumps(config))
                with patch('shutil.which', side_effect=lambda name: {
                    'spectacle': '/usr/bin/spectacle',
                    'dolphin': '/usr/bin/dolphin',
                }.get(name)), patch.dict(os.environ, {
                    'XDG_CURRENT_DESKTOP': 'KDE',
                    'XDG_SESSION_TYPE': 'wayland',
                    'FLATPAK_ID': '',
                    'SNAP': '',
                }, clear=False), patch.object(
                    actions, '_sandbox_blocks_screenshot_substitution', return_value=False,
                ):
                    result = actions.load_actions_from_config()
                self.assertEqual(result[6][2], 'dolphin')
                self.assertEqual(result[4][2], 'spectacle')
                self.assertNotIn('portal_screenshot.py', result[4][2])
            slices = [dict(action_id='files', type='exec', command='dolphin') for _ in range(8)]
            actions.CONFIG_FILE.write_text(json.dumps({'radial_menu': {'slices': slices}}))
            before = actions.CONFIG_FILE.read_bytes()
            with patch('shutil.which', return_value='/usr/bin/dolphin'):
                self.assertEqual(actions.load_actions_from_config()[0][2], 'dolphin')
            with patch('shutil.which', return_value=None):
                self.assertIn('portal_open_folder.py', actions.load_actions_from_config()[0][2])
            self.assertEqual(actions.CONFIG_FILE.read_bytes(), before)
            slices[0]['command'] = 'dolphin /tmp'
            actions.PROFILES_FILE.write_text(json.dumps({'hardware': {'example': {'slices': slices}}}))
            with patch.object(actions, 'ACTIVE_APP', 'example'):
                self.assertEqual(actions.load_actions_from_config()[0][2], 'dolphin /tmp')

    def test_uri_encoding_without_local_access(self):
        with patch.object(folders, 'show_folder', return_value=0) as show, \
                patch.object(folders.subprocess, 'run') as run:
            self.assertEqual(folders.open_folder('/not-mounted/a b#é'), 0)
            show.assert_called_once_with('file:///not-mounted/a%20b%23%C3%A9')
            run.assert_not_called()

    def test_native_fallback_and_failure(self):
        with patch.object(folders, 'show_folder', return_value=3), \
                patch.object(folders, 'sandboxed', return_value=False), \
                patch.object(folders.subprocess, 'run', side_effect=[FileNotFoundError(), Mock(returncode=0)]) as run:
            self.assertEqual(folders.open_folder('/a b', ['dolphin', '/a b']), 0)
            self.assertEqual(run.call_args_list[0].args[0], ['xdg-open', '/a b'])
            self.assertEqual(run.call_args_list[1].args[0], ['dolphin', '/a b'])
        with patch.object(folders, 'show_folder', return_value=3), \
                patch.object(folders, 'sandboxed', return_value=False), \
                patch.object(folders.subprocess, 'run', return_value=Mock(returncode=1)):
            self.assertEqual(folders.open_folder('/tmp'), 1)

    def test_denial_and_sandbox_never_launch_fallbacks(self):
        for result, sandbox in ((1, False), (1, True), (3, True)):
            with patch.object(folders, 'show_folder', return_value=result), \
                    patch.object(folders, 'sandboxed', return_value=sandbox), \
                    patch.object(folders.subprocess, 'run') as run:
                self.assertEqual(folders.open_folder('/tmp', ['dolphin']), 1)
                run.assert_not_called()

    def test_missing_optional_gi(self):
        with patch.object(folders, 'Gio', None):
            self.assertEqual(folders.show_folder('file:///tmp'), 3)


if __name__ == '__main__':
    unittest.main()
