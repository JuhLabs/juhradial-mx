#!/usr/bin/env python3
"""
JuhRadial MX - Interactive screenshot via the freedesktop Screenshot portal.

Standalone helper spawned by the overlay's screenshot action. The portal
Screenshot call is asynchronous: it returns a Request handle and the result
(the screenshot uri) arrives later on that Request's Response signal. The
portal also cancels the pending Request the instant the caller's D-Bus
connection drops, so a one-shot `gdbus call` dismisses the interactive picker
the moment gdbus exits. This helper holds its bus connection open on a GLib
main loop until Response arrives, so the picker stays up for the user.

Prints the screenshot uri to stdout and exits 0 on success or user cancellation.
Exits 1 on portal failure or timeout. Optional --fallback ARGV is used only when
portal support is unavailable, never after cancellation or permission denial.

SPDX-License-Identifier: GPL-3.0
"""

import sys
import secrets
import subprocess
import argparse

try:
    from gi.repository import Gio, GLib
except ImportError:
    Gio = GLib = None


PORTAL_NAME = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
SCREENSHOT_IFACE = "org.freedesktop.portal.Screenshot"
REQUEST_IFACE = "org.freedesktop.portal.Request"
TIMEOUT_SECONDS = 300


def capture():
    if Gio is None:
        return 3  # Optional portal dependency unavailable; native fallback allowed.
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    except GLib.Error as exc:
        sys.stderr.write(
            f"portal_screenshot: cannot connect to session bus: {exc}\n"
        )
        return 3

    # handle_token must be a valid object path element ([A-Za-z0-9_]); a random
    # hex suffix keeps it unique and non-guessable, per the portal spec.
    token = "juhradial_" + secrets.token_hex(8)

    # Expected Request object path (portal spec, since xdg-desktop-portal 0.9):
    # /org/freedesktop/portal/desktop/request/<SENDER>/<TOKEN>, where SENDER is
    # our unique bus name with the leading ':' stripped and every '.' -> '_'.
    sender = bus.get_unique_name()[1:].replace(".", "_")
    request_path = f"/org/freedesktop/portal/desktop/request/{sender}/{token}"

    loop = GLib.MainLoop()
    state = {"code": 1}

    def on_response(_conn, _sender, _path, _iface, _signal, params, *_user):
        response, results = params.unpack()
        if response == 0:
            uri = results.get("uri", "")
            if uri:
                print(uri)
        # Cancellation is final: never open a second capture UI after dismissal.
        state["code"] = 0 if response in (0, 1) else 1
        loop.quit()

    # Subscribe to Response BEFORE calling Screenshot: the spec requires this so
    # the portal cannot reply before we are listening (the race this helper is
    # here to avoid).
    sub_id = bus.signal_subscribe(
        PORTAL_NAME, REQUEST_IFACE, "Response", request_path, None,
        Gio.DBusSignalFlags.NONE, on_response,
    )

    options = {
        "handle_token": GLib.Variant("s", token),
        "interactive": GLib.Variant("b", True),
    }
    try:
        reply = bus.call_sync(
            PORTAL_NAME, PORTAL_PATH, SCREENSHOT_IFACE, "Screenshot",
            GLib.Variant("(sa{sv})", ("", options)),
            GLib.VariantType.new("(o)"),
            Gio.DBusCallFlags.NONE, -1, None,
        )
    except GLib.Error as exc:
        sys.stderr.write(f"portal_screenshot: Screenshot call failed: {exc}\n")
        bus.signal_unsubscribe(sub_id)
        name = Gio.DBusError.get_remote_error(exc) or ""
        unavailable = ("ServiceUnknown", "NameHasNoOwner", "UnknownMethod", "UnknownInterface", "NotSupported")
        return 3 if name.rsplit(".", 1)[-1] in unavailable else 1

    # Older portals may return a different handle than we precomputed; if so,
    # move the subscription onto the returned path (spec-recommended fallback).
    handle = reply.unpack()[0]
    if handle != request_path:
        bus.signal_unsubscribe(sub_id)
        sub_id = bus.signal_subscribe(
            PORTAL_NAME, REQUEST_IFACE, "Response", handle, None,
            Gio.DBusSignalFlags.NONE, on_response,
        )

    def on_timeout():
        sys.stderr.write(
            "portal_screenshot: timed out waiting for the portal response\n"
        )
        state["code"] = 1
        bus.call(PORTAL_NAME, handle, REQUEST_IFACE, "Close", None, None,
                 Gio.DBusCallFlags.NONE, 1000, None, None, None)
        loop.quit()
        return GLib.SOURCE_REMOVE

    timer = GLib.timeout_add_seconds(TIMEOUT_SECONDS, on_timeout)
    try:
        loop.run()
        return state["code"]
    finally:
        bus.signal_unsubscribe(sub_id)
        if GLib.MainContext.default().find_source_by_id(timer):
            GLib.source_remove(timer)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fallback", nargs=argparse.REMAINDER, default=[])
    args = parser.parse_args(argv)
    result = capture()
    if result == 3 and args.fallback:
        try:
            return subprocess.run(args.fallback, check=False).returncode
        except OSError as exc:
            print(f"portal_screenshot: fallback failed: {exc}", file=sys.stderr)
    return 1 if result == 3 else result


if __name__ == "__main__":
    sys.exit(main())
