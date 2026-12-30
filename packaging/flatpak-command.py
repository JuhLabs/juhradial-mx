#!/usr/bin/python3
"""Restricted desktop actions. Never invokes a host-command service."""
import os
from pathlib import Path
import shlex
import subprocess
import sys

BASE = Path('/app/share/juhradial')
UNAVAILABLE = {'kwrite', 'kcalc', 'gnome-calculator', 'qalculate-gtk', 'xcalc',
               'gnome-text-editor', 'gnome-characters', 'plasma-emojier',
               'cosmic-edit', 'ibus'}
CALCULATOR_PRESET = 'kcalc || gnome-calculator || qalculate-gtk || xcalc'
VOLUME_KEYS = {
    'pactl set-sink-volume @DEFAULT_SINK@ +5%': 115,
    'pactl set-sink-volume @DEFAULT_SINK@ -5%': 114,
    'pactl set-sink-mute @DEFAULT_SINK@ toggle': 113,
}


def plan(command, shell=False):
    args = shlex.split(command)
    if not args:
        raise ValueError('Empty command')
    if command.strip() == CALCULATOR_PRESET or args[0] in UNAVAILABLE:
        raise ValueError('This host application action is unavailable in the restricted Flatpak. Use a desktop shortcut instead.')
    if len(args) > 1 and args[1].endswith('/bridge/host_applications.py'):
        raise ValueError('This action was saved by the older host-access prototype. Reassign it to a supported action.')
    if command.strip() in VOLUME_KEYS:
        key = VOLUME_KEYS[command.strip()]
        return ['ydotool', 'key', f'{key}:1', f'{key}:0']
    if args == ['loginctl', 'lock-session']:
        return ['gdbus', 'call', '--session', '--dest', 'org.freedesktop.ScreenSaver',
                '--object-path', '/ScreenSaver', '--method', 'org.freedesktop.ScreenSaver.Lock']
    if args in (['spectacle'], ['flameshot', 'gui'], ['gnome-screenshot', '--interactive'], ['cosmic-screenshot']):
        return [sys.executable, str(BASE / 'portal_screenshot.py')]
    if args in (['dolphin'], ['nautilus'], ['cosmic-files']):
        return [sys.executable, str(BASE / 'portal_open_folder.py')]
    # Shell actions keep their syntax, but run entirely inside the sandbox.
    return ['sh', '-c', command] if shell else args


def main():
    if sys.argv[1:] == ['--emoji']:
        raise ValueError('The desktop emoji application is unavailable in this Flatpak. Use your desktop emoji shortcut.')
    if len(sys.argv) != 3 or sys.argv[1] not in ('--exec', '--shell'):
        raise ValueError('Expected --exec COMMAND or --shell COMMAND')
    argv = plan(sys.argv[2], shell=sys.argv[1] == '--shell')
    os.execvp(argv[0], argv)


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError) as error:
        message = str(error)
        print('Desktop action failed: ' + message, file=sys.stderr)
        subprocess.run(['notify-send', 'JuhRadial MX', message], check=False, timeout=3)
        sys.exit(1)
