#!/usr/bin/python3
"""Supervise bundled processes, using app-private IPC across Flatpak instances."""
import fcntl
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time

APP_ROOT = Path('/app')
BASE = APP_ROOT / 'share/juhradial'
runtime = Path(os.environ['XDG_RUNTIME_DIR']) / 'app' / os.environ['FLATPAK_ID']
runtime.mkdir(mode=0o700, parents=True, exist_ok=True)
# KWin needs a host-visible script path; the app runtime is already shared.
os.environ['TMPDIR'] = str(runtime)
settings = [sys.executable, str(BASE / 'settings-qt/main.py')]
if len(sys.argv) > 1 and sys.argv[1] == '--python':
    os.execv(sys.executable, [sys.executable] + sys.argv[2:])
# Read-only helper commands (settings-qt/bridge/ctl.py): status, doctor, dpi, ...
if len(sys.argv) > 1 and sys.argv[1] in ('status', 'doctor', 'dpi', 'host', 'keypad-page',
                                         'reload', 'help', '--help', '-h'):
    os.execv(sys.executable, [sys.executable, str(BASE / 'settings-qt/bridge/ctl.py')] + sys.argv[1:])
control_path = runtime / 'supervisor.sock'
lock = (runtime / 'supervisor.lock').open('w')
try:
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError:
    def send(command):
        # The first instance holds the lock before it binds the socket, and a
        # crashed one can leave a stale socket file: retry briefly, then say so.
        deadline = time.monotonic() + 3
        while True:
            try:
                with socket.socket(socket.AF_UNIX) as client:
                    client.settimeout(3)
                    client.connect(str(control_path))
                    client.sendall(command.encode())
                return
            except OSError as error:
                if time.monotonic() >= deadline:
                    sys.exit('JuhRadial MX is starting or not responding (' + str(error) + '); try again in a moment.')
                time.sleep(.2)

    for command in ('restart-daemon', 'restart-overlay', 'quit'):
        if '--' + command in sys.argv:
            send(command)
            sys.exit(0)
    if '--background' in sys.argv:
        sys.exit(0)
    send('settings')
    sys.exit(0)

if '--quit' in sys.argv:
    sys.exit(0)

# Do not mix a native installation's daemon with this app's private config.
for name in ('org.kde.juhradialmx', 'org.kde.juhradialmx.overlay'):
    try:
        check = subprocess.run(['dbus-send', '--session', '--print-reply',
                                '--dest=org.freedesktop.DBus', '/org/freedesktop/DBus',
                                'org.freedesktop.DBus.NameHasOwner', 'string:' + name],
                               capture_output=True, text=True, timeout=3)
    except subprocess.TimeoutExpired:
        sys.exit('Session bus did not answer; is a desktop session running?')
    if check.returncode or 'boolean true' in check.stdout:
        sys.exit('Session bus unavailable or another JuhRadial instance is running: ' + name)

control_path.unlink(missing_ok=True)
control = socket.socket(socket.AF_UNIX)
control.bind(str(control_path))
os.chmod(control_path, 0o600)
control.listen(4)
control.settimeout(1)
children = []
stopping = False

def stop(*_):
    global stopping
    stopping = True

signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)

def launch(command):
    child = subprocess.Popen(command)
    children.append(child)
    return child

def terminate(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()

# Private input helper: no host ydotool service or shared host socket required.
input_helper = None
if os.environ.get('FLATPAK_ID'):
    input_socket = runtime / 'ydotool.sock'
    os.environ['YDOTOOL_SOCKET'] = str(input_socket)
    input_socket.unlink(missing_ok=True)
    input_helper = launch([str(APP_ROOT / 'bin/ydotoold'),
                           '--socket-path=' + str(input_socket), '--socket-perm=0600'])
    deadline = time.monotonic() + 3
    while not input_socket.exists() and input_helper.poll() is None and time.monotonic() < deadline:
        time.sleep(.05)
    if not input_socket.exists():
        print('Bundled input helper unavailable; check /dev/uinput access. Shortcuts may fail.', flush=True)
        print('Host setup is needed once: bash "$(flatpak info --show-location ' + os.environ['FLATPAK_ID'] + ')/files/share/juhradial/host-setup.sh"', flush=True)

config = Path(os.environ['XDG_CONFIG_HOME']) / 'juhradial/config.json'
daemon_command = [str(APP_ROOT / 'bin/juhradiald'), '--config', str(config)]
overlay_command = [sys.executable, str(BASE / 'juhradial-overlay.py')]
daemon = launch(daemon_command)
overlay = launch(overlay_command)
if not any(arg in sys.argv for arg in ('--background', '--restart-daemon', '--restart-overlay')):
    launch(settings + sys.argv[1:])
try:
    # A process that ran for a minute counts as healthy again, so only a
    # crash loop stops the app, not three crashes spread over weeks.
    STABLE_S = 60
    failures = overlay_failures = 0
    daemon_started = overlay_started = time.monotonic()
    while not stopping:
        try:
            client, _ = control.accept()
        except socket.timeout:
            client = None
        if client is not None:
            with client:
                client.settimeout(1)
                try:
                    command = client.recv(64).decode('ascii')
                except (TimeoutError, UnicodeError):
                    command = ''
            if command == 'settings':
                launch(settings)
            elif command == 'quit':
                stopping = True
            elif command == 'restart-overlay':
                terminate(overlay)
                overlay = launch(overlay_command)
                overlay_started = time.monotonic()
                overlay_failures = 0
            elif command == 'restart-daemon':
                terminate(daemon)
                daemon = launch(daemon_command)
                daemon_started = time.monotonic()
                failures = 0
        if daemon.poll() is not None:
            if time.monotonic() - daemon_started > STABLE_S:
                failures = 0
            if daemon.returncode == 0 or failures >= 3:
                print('Daemon stopped or repeatedly failed; stopping bundled processes', flush=True)
                break
            failures += 1
            print(f'Daemon exited ({daemon.returncode}); restarting', flush=True)
            time.sleep(1)
            if not stopping:
                daemon = launch(daemon_command)
                daemon_started = time.monotonic()
        if overlay.poll() is not None and not stopping:
            if time.monotonic() - overlay_started > STABLE_S:
                overlay_failures = 0
            if overlay.returncode == 0 or overlay_failures >= 3:
                print('Overlay stopped or repeatedly failed; stopping bundled processes', flush=True)
                break
            overlay_failures += 1
            print(f'Overlay exited ({overlay.returncode}); restarting', flush=True)
            time.sleep(1)
            overlay = launch(overlay_command)
            overlay_started = time.monotonic()
finally:
    for child in children:
        terminate(child)
    control.close()
    control_path.unlink(missing_ok=True)
    if os.environ.get('FLATPAK_ID'):
        input_socket.unlink(missing_ok=True)
    # These transient scripts were loaded by our daemon, not installed on disk.
    for plugin in ('juhradialmx-active-window', 'juhradialmx-cursor-screen'):
        subprocess.run(['dbus-send', '--session', '--print-reply', '--dest=org.kde.KWin',
                        '/Scripting', 'org.kde.kwin.Scripting.unloadScript', 'string:' + plugin],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3)
