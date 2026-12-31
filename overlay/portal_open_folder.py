#!/usr/bin/env python3
"""Open a folder in the desktop file manager, never in a folder picker.

The historical helper name also provides a shared entry point for packaging.
FileManager1 is a freedesktop interface, not an XDG portal. It interprets URIs
in the file manager's filesystem namespace; callers must supply host paths.
SPDX-License-Identifier: GPL-3.0
"""
import argparse
import os
from pathlib import Path
import subprocess
import sys

try:
    from gi.repository import Gio, GLib
except ImportError:
    Gio = GLib = None

NAME = "org.freedesktop.FileManager1"
PATH = "/org/freedesktop/FileManager1"
UNAVAILABLE = {
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.DBus.Error.UnknownMethod",
    "org.freedesktop.DBus.Error.UnknownInterface",
    "org.freedesktop.DBus.Error.NotSupported",
}


def sandboxed():
    return bool(os.environ.get("FLATPAK_ID") or Path("/.flatpak-info").exists()
                or os.environ.get("SNAP"))


def show_folder(uri):
    """Return 0 on success, 3 if unavailable, 1 for denial/other failure."""
    if Gio is None:
        return 3
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    except GLib.Error as exc:
        print(f"file manager: session bus unavailable: {exc}", file=sys.stderr)
        return 3
    try:
        bus.call_sync(NAME, PATH, NAME, "ShowFolders",
                      GLib.Variant("(ass)", ([uri], os.environ.get("DESKTOP_STARTUP_ID", ""))),
                      GLib.VariantType.new("()"), Gio.DBusCallFlags.NONE, 5000, None)
        return 0
    except GLib.Error as exc:
        print(f"file manager: ShowFolders failed: {exc}", file=sys.stderr)
        return 3 if Gio.DBusError.get_remote_error(exc) in UNAVAILABLE else 1


def open_folder(folder, fallback=()):
    # Do not stat/resolve: a host folder may not be visible in a sandbox, and
    # resolving sandbox symlinks can change the meaning of a host-side URI.
    path = Path(folder).expanduser().absolute()
    uri = path.as_uri()
    result = show_folder(uri)
    if result != 3:
        return result
    if sandboxed():
        print("file manager: desktop interface unavailable in this sandbox", file=sys.stderr)
        return 1
    # xdg-open honors the native desktop's default directory handler. Explicit
    # argv avoids shell interpretation of spaces, quotes and metacharacters.
    for command in (["xdg-open", str(path)], list(fallback)):
        if not command:
            continue
        try:
            if subprocess.run(command, check=False).returncode == 0:
                return 0
        except OSError:
            # This program is missing or could not be started. Try the next opener.
            pass
    print("file manager: no supported folder opener is available", file=sys.stderr)
    return 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", nargs="?", default=str(Path.home()))
    parser.add_argument("--fallback", nargs=argparse.REMAINDER, default=[])
    args = parser.parse_args(argv)
    return open_folder(args.folder, args.fallback)


if __name__ == "__main__":
    sys.exit(main())
