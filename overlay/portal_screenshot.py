#!/usr/bin/env python3
"""Capture one screenshot through org.freedesktop.portal.Screenshot.

Three output modes share this capture:

    portal_screenshot.py --output clipboard
    portal_screenshot.py --output save
    portal_screenshot.py --output both

The portal call is asynchronous. This process keeps its bus connection open
until Response arrives, reads the image before it returns, and never starts
another capture tool after cancellation, denial, or failure.

Clipboard bytes are given to a detached holder before this process exits. A
Wayland selection owner has to stay alive or a later paste finds an empty
clipboard. SaveFile only chooses a destination; this process writes the PNG.

Exit status: 0 when the requested output succeeded, including a clipboard copy
whose save was cancelled; 2 when the user cancelled before any output
succeeded; 3 when the portal interface is missing; 1 for other failures,
including a missing PyGObject install. A missing PyGObject is not reported as
a desktop that has no Screenshot portal, and it does not start another tool.

Portal Request response 1 is the only user cancellation. Response 2 and any
other D-Bus error are failures: they are diagnosed and notified, and they do
not select another capture tool. The save helper's own cancel result is not
portal response 2.

SPDX-License-Identifier: GPL-3.0
"""

import datetime
import os
import secrets
import shutil
import subprocess
import sys
from pathlib import Path

try:
    from gi.repository import Gio, GLib
except ImportError:
    Gio = GLib = None


PORTAL_NAME = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
SCREENSHOT_IFACE = "org.freedesktop.portal.Screenshot"
FILE_CHOOSER_IFACE = "org.freedesktop.portal.FileChooser"
REQUEST_IFACE = "org.freedesktop.portal.Request"
TIMEOUT_SECONDS = 300
UNAVAILABLE = {"ServiceUnknown", "NameHasNoOwner", "UnknownMethod", "UnknownInterface", "NotSupported"}
DENIED = {"NotAllowed", "AccessDenied"}
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
OUTPUTS = ("clipboard", "save", "both")

# org.freedesktop.portal.Request response values. These are not process exits.
PORTAL_SUCCESS = 0
PORTAL_CANCELLED = 1
PORTAL_FAILED = 2
# save_png returns this when the user dismisses SaveFile. It deliberately
# matches the process exit for a cancelled capture, and it must not be produced
# from PORTAL_FAILED.
SAVE_CANCELLED = 2
# PyGObject could not be imported. This is not "the portal is missing" (3).
MISSING_PYGOBJECT = 6
PYGOBJECT_SUMMARY = "Screenshot support unavailable"
PYGOBJECT_BODY = (
    "Screenshot support requires PyGObject (Python GObject introspection). "
    "Please install it using your distribution's package manager."
)


def valid_png(data):
    blob = bytes(data) if isinstance(data, (bytes, bytearray)) else b""
    return blob.startswith(PNG_SIGNATURE) and blob.endswith(b"IEND\xaeB`\x82")


def _remote_name(exc):
    if Gio is None:
        return ""
    return Gio.DBusError.get_remote_error(exc) or ""


def _classify(name):
    """Map a D-Bus error name to an outcome. Unknown errors are not cancellation."""
    tail = name.rsplit(".", 1)[-1]
    if tail in UNAVAILABLE:
        return 3
    if tail in DENIED:
        return 4
    return PORTAL_FAILED


def screenshot_status(response, read_error=""):
    """Map a portal Response code to an outcome.

    0 is success and 1 is user cancellation. Response 2, and any other code,
    is a failure here. Screenshot dismissals that arrive as response 2 with no
    uri are remapped to cancellation in ``call_request`` before this runs for
    that path. A failed image read is not a cancellation either.
    """
    if read_error:
        return 5
    if response == PORTAL_SUCCESS:
        return PORTAL_SUCCESS
    if response == PORTAL_CANCELLED:
        return PORTAL_CANCELLED
    return PORTAL_FAILED


def read_uri_bytes(uri):
    """Read a portal URI immediately. The temporary screenshot may be deleted."""
    if Gio is None:
        raise RuntimeError("GIO is required to read a portal URI")
    gfile = Gio.File.new_for_uri(uri)
    stream = gfile.read(None)
    chunks = []
    try:
        while True:
            chunk = stream.read_bytes(1024 * 1024, None).get_data()
            if not chunk:
                break
            chunks.append(bytes(chunk))
    finally:
        stream.close(None)
    return b"".join(chunks)


def write_png(uri, data):
    """Replace a destination with a complete PNG. A mismatch deletes the file."""
    if not valid_png(data):
        raise ValueError("refusing to write an image that is not a PNG")
    if Gio is None:
        raise RuntimeError("GIO is required to write a portal destination")
    gfile = Gio.File.new_for_uri(uri)
    gfile.replace_contents(bytes(data), None, False, Gio.FileCreateFlags.NONE, None)
    try:
        written = read_uri_bytes(uri)
    except Exception as exc:
        # Some document-portal destinations can be written but not read back.
        # replace_contents already failed atomically if the write itself failed.
        print(f"portal_screenshot: saved file could not be re-read: {exc}", file=sys.stderr)
        return
    if written != bytes(data):
        try:
            gfile.delete(None)
        except GLib.Error:
            # Deletion is best-effort. The mismatch is still reported below.
            pass
        raise OSError("saved file did not match the captured image")


def _tr(text):
    """Translate with the overlay catalogs. English remains the fallback.

    gettext does not need PyGObject, so this still works when gi is missing.
    """
    try:
        from i18n import _ as translate
    except Exception:
        return text
    return translate(text)


def _notify_with_gio(summary, body):
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        bus.call_sync(
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            GLib.Variant("(susssasa{sv}i)", (
                "JuhRadial MX", 0, "camera-photo", summary, body, [], {}, -1)),
            GLib.VariantType.new("(u)"),
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        )
    except Exception as exc:
        print(f"portal_screenshot: notification failed: {exc}", file=sys.stderr)


def _notify_without_pygobject(summary, body):
    """Hand the text to notify-send. This does not import Gio or GLib."""
    try:
        subprocess.run(
            ["notify-send", "-a", "JuhRadial MX", "-i", "camera-photo", summary, body],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except OSError as exc:
        print(f"portal_screenshot: notification failed: {exc}", file=sys.stderr)


def notify(summary, body):
    print(f"portal_screenshot: {summary}: {body}", file=sys.stderr)
    if Gio is not None and GLib is not None:
        _notify_with_gio(summary, body)
        return
    _notify_without_pygobject(summary, body)


def call_request(interface, method, build_variant, timeout=TIMEOUT_SECONDS):
    """Invoke a portal method and wait for Request::Response.

    build_variant(token) returns the method argument. The screenshot URI, when
    present, is read before this function returns and stored as results['_png'].
    Codes: 0 success, 1 user cancellation, 2 portal or D-Bus failure,
    3 interface unavailable, 4 permission denied, 5 timeout or unreadable image,
    6 PyGObject is not installed. Code 6 is not an unavailable portal.
    """
    if Gio is None or GLib is None:
        return MISSING_PYGOBJECT, {}
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    except GLib.Error as exc:
        print(f"portal_screenshot: cannot connect to session bus: {exc}", file=sys.stderr)
        return 3, {}

    token = "juhradial_" + secrets.token_hex(8)
    sender = bus.get_unique_name()[1:].replace(".", "_")
    request_path = f"/org/freedesktop/portal/desktop/request/{sender}/{token}"
    loop = GLib.MainLoop()
    state = {"code": PORTAL_FAILED, "results": {}}

    def on_response(_conn, _sender, _path, _iface, _signal, params, *_user):
        response, results = params.unpack()
        results = dict(results or {})
        state["results"] = results
        # Screenshot response 2 without a uri is GNOME's dismiss path. Treat it
        # like cancel. SaveFile response 2 stays a failure.
        if (
            method == "Screenshot"
            and response == PORTAL_FAILED
            and not results.get("uri")
        ):
            state["code"] = PORTAL_CANCELLED
        else:
            state["code"] = screenshot_status(response)
            if response not in (PORTAL_SUCCESS, PORTAL_CANCELLED):
                print(
                    f"portal_screenshot: {method} ended with portal response {response}",
                    file=sys.stderr,
                )
        uri = results.get("uri", "") if response == PORTAL_SUCCESS else ""
        if uri:
            try:
                state["results"]["_png"] = read_uri_bytes(uri)
            except Exception as exc:
                state["read_error"] = str(exc)
        loop.quit()

    sub_id = bus.signal_subscribe(
        PORTAL_NAME, REQUEST_IFACE, "Response", request_path, None,
        Gio.DBusSignalFlags.NONE, on_response,
    )
    try:
        reply = bus.call_sync(
            PORTAL_NAME, PORTAL_PATH, interface, method, build_variant(token),
            GLib.VariantType.new("(o)"), Gio.DBusCallFlags.NONE, -1, None,
        )
    except GLib.Error as exc:
        bus.signal_unsubscribe(sub_id)
        print(f"portal_screenshot: {method} failed: {exc}", file=sys.stderr)
        return _classify(_remote_name(exc)), {}

    handle = reply.unpack()[0]
    if handle != request_path:
        bus.signal_unsubscribe(sub_id)
        sub_id = bus.signal_subscribe(
            PORTAL_NAME, REQUEST_IFACE, "Response", handle, None,
            Gio.DBusSignalFlags.NONE, on_response,
        )

    def on_timeout():
        print("portal_screenshot: timed out waiting for the portal response", file=sys.stderr)
        state["code"] = 5
        bus.call(PORTAL_NAME, handle, REQUEST_IFACE, "Close", None, None,
                 Gio.DBusCallFlags.NONE, 1000, None, None, None)
        loop.quit()
        return GLib.SOURCE_REMOVE

    timer = GLib.timeout_add_seconds(timeout, on_timeout)
    try:
        loop.run()
    finally:
        bus.signal_unsubscribe(sub_id)
        if GLib.MainContext.default().find_source_by_id(timer):
            GLib.source_remove(timer)
    if state.get("read_error"):
        print(f"portal_screenshot: could not read screenshot: {state['read_error']}", file=sys.stderr)
        return screenshot_status(state["code"], state["read_error"]), state["results"]
    return state["code"], state["results"]


def capture_png():
    """Return (code, png). code 0 carries valid PNG bytes.

    code 1 is user cancellation. code 2 is a portal or D-Bus failure, not a
    cancellation, and this function does not try another capture tool.
    """
    if GLib is None or Gio is None:
        return MISSING_PYGOBJECT, None

    def build(token):
        options = {
            "handle_token": GLib.Variant("s", token),
            "interactive": GLib.Variant("b", True),
        }
        return GLib.Variant("(sa{sv})", ("", options))

    code, results = call_request(SCREENSHOT_IFACE, "Screenshot", build)
    if code != 0:
        return code, None
    png = results.get("_png")
    if not valid_png(png):
        print("portal_screenshot: portal response did not include a PNG", file=sys.stderr)
        return 5, None
    return 0, bytes(png)


def suggested_name(moment=None):
    moment = moment or datetime.datetime.now()
    return moment.strftime("Screenshot_%Y-%m-%d_%H-%M-%S.png")


def chosen_save_uri(results):
    uris = results.get("uris")
    if isinstance(uris, (list, tuple)) and uris:
        return str(uris[0])
    return str(results.get("uri") or "")


def save_png(png, moment=None):
    """Return 0 on write, SAVE_CANCELLED when the user cancels, or a failure code.

    Portal response 2 is a failure. It is returned as 1 so it cannot be read
    as SAVE_CANCELLED. A missing destination after success is a dismissal, not
    a completed write.
    """
    if GLib is None or Gio is None:
        return MISSING_PYGOBJECT
    name = suggested_name(moment)

    def build(token):
        options = {
            "handle_token": GLib.Variant("s", token),
            "current_name": GLib.Variant("s", name),
            "filters": GLib.Variant("a(sa(us))", [("PNG image", [(1, "image/png"), (0, "*.png")])]),
        }
        return GLib.Variant("(ssa{sv})", ("", "Save Screenshot", options))

    code, results = call_request(FILE_CHOOSER_IFACE, "SaveFile", build)
    if code == PORTAL_CANCELLED:
        return SAVE_CANCELLED
    if code == PORTAL_FAILED:
        return 1
    if code != PORTAL_SUCCESS:
        return code
    uri = chosen_save_uri(results)
    if not uri:
        return SAVE_CANCELLED
    try:
        write_png(uri, png)
    except Exception as exc:
        print(f"portal_screenshot: could not save screenshot: {exc}", file=sys.stderr)
        return 1
    return 0


def _detach_stdio():
    devnull = os.open(os.devnull, os.O_RDWR)
    try:
        os.dup2(devnull, 0)
        os.dup2(devnull, 1)
        os.dup2(devnull, 2)
    finally:
        os.close(devnull)


def _init_ok(checked):
    return bool(checked[0] if isinstance(checked, tuple) else checked)


def _serve_gtk(png):
    try:
        import gi
        gi.require_version("Gdk", "4.0")
        gi.require_version("Gtk", "4.0")
        from gi.repository import Gdk, Gtk
    except Exception:
        return False
    if not _init_ok(Gtk.init_check()):
        return False
    display = Gdk.Display.get_default()
    if display is None:
        return False
    clipboard = display.get_clipboard()
    provider = Gdk.ContentProvider.new_for_bytes("image/png", GLib.Bytes.new(png))
    if not clipboard.set_content(provider):
        return False
    sys.stdout.write("ready\n")
    sys.stdout.flush()
    _detach_stdio()
    loop = GLib.MainLoop()
    state = {"ignore_own_change": True}

    def on_changed(_clipboard):
        if state["ignore_own_change"]:
            state["ignore_own_change"] = False
            return
        loop.quit()

    clipboard.connect("changed", on_changed)
    loop.run()
    return True


def serve_clipboard(png):
    """Own image/png until another client replaces the selection."""
    if not valid_png(png):
        print("clipboard data is not a PNG", file=sys.stderr)
        return 1
    sink = os.environ.get("JUH_CLIPBOARD_SINK")
    if sink:
        Path(sink).write_bytes(bytes(png))
        sys.stdout.write("ready\n")
        sys.stdout.flush()
        return 0
    if shutil.which("wl-copy"):
        result = subprocess.run(["wl-copy", "--type", "image/png"], input=bytes(png), check=False)
        if result.returncode == 0:
            sys.stdout.write("ready\n")
            sys.stdout.flush()
            return 0
    if _serve_gtk(png):
        return 0
    print("no clipboard service is available", file=sys.stderr)
    return 1


def start_clipboard_holder(png):
    """Give the PNG to a holder that survives this process and wait until it is ready."""
    proc = subprocess.Popen(
        [sys.executable, os.path.abspath(__file__), "--serve-clipboard"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    proc.stdin.write(bytes(png))
    proc.stdin.close()
    ready = proc.stdout.readline()
    err = b""
    if proc.stderr is not None:
        os.set_blocking(proc.stderr.fileno(), False)
        try:
            err = proc.stderr.read() or b""
        except BlockingIOError:
            err = b""
    if ready.strip() != b"ready" or proc.poll() not in (None, 0):
        detail = (err or ready or b"clipboard holder failed").decode(errors="replace").strip()
        raise RuntimeError(detail or "clipboard holder failed")


def deliver(png, mode):
    """Copy and/or save one captured PNG. This never takes another screenshot."""
    if mode not in OUTPUTS:
        raise ValueError(mode)
    copied = False
    copy_error = ""
    if mode in ("clipboard", "both"):
        try:
            start_clipboard_holder(png)
            copied = True
        except Exception as exc:
            copy_error = str(exc)
            if mode == "clipboard":
                notify(_tr("Screenshot was not copied"), copy_error)
                return 1
    saved = None
    if mode in ("save", "both"):
        saved = save_png(png)
    if mode == "clipboard":
        notify(_tr("Screenshot copied"), _tr("The image is on the clipboard."))
        return 0
    if mode == "save":
        if saved == 0:
            notify(_tr("Screenshot saved"), _tr("The image was written to the selected file."))
            return 0
        if saved == SAVE_CANCELLED:
            return 2
        if saved == 4:
            notify(
                _tr("Could not save screenshot"),
                _tr("Permission to choose a destination was denied."),
            )
        elif saved == 3:
            notify(
                _tr("Could not save screenshot"),
                _tr("The file chooser portal is unavailable."),
            )
        else:
            notify(_tr("Could not save screenshot"), _tr("The image was not written."))
        return 1 if saved not in (3,) else 3
    # both: clipboard success survives a cancelled or failed save.
    if copied and saved == 0:
        notify(
            _tr("Screenshot copied and saved"),
            _tr("The same image is on the clipboard and in the selected file."),
        )
        return 0
    if copied:
        if saved == SAVE_CANCELLED:
            notify(
                _tr("Screenshot copied"),
                _tr("Saving was cancelled. The image remains on the clipboard."),
            )
        else:
            notify(
                _tr("Screenshot copied"),
                _tr("The image could not be saved. It remains on the clipboard."),
            )
        return 0
    if saved == 0:
        notify(
            _tr("Screenshot saved"),
            _tr("The image was written, but it could not be copied to the clipboard."),
        )
        return 0
    if saved == SAVE_CANCELLED:
        notify(
            _tr("Screenshot was not copied"),
            copy_error or _tr("Clipboard persistence failed."),
        )
        return 1
    notify(
        _tr("Screenshot failed"),
        copy_error or _tr("The image could not be copied or saved."),
    )
    return 1


def run(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv[:1] == ["--serve-clipboard"]:
        return serve_clipboard(sys.stdin.buffer.read())
    if len(argv) != 2 or argv[0] != "--output" or argv[1] not in OUTPUTS:
        print("usage: portal_screenshot.py --output clipboard|save|both", file=sys.stderr)
        return 1
    code, png = capture_png()
    if code == PORTAL_CANCELLED:
        return 2
    if code == MISSING_PYGOBJECT:
        notify(_tr(PYGOBJECT_SUMMARY), _tr(PYGOBJECT_BODY))
        return 1
    if code in (PORTAL_FAILED, 5):
        notify(
            _tr("Screenshot failed"),
            _tr("The screenshot portal did not return an image."),
        )
        return 1
    if code == 4:
        notify(
            _tr("Screenshot permission denied"),
            _tr("The desktop refused the screenshot request."),
        )
        return 1
    if code == 3:
        notify(
            _tr("Screenshot portal unavailable"),
            _tr("This desktop does not offer the Screenshot portal."),
        )
        return 3
    if code != 0 or not valid_png(png):
        notify(
            _tr("Screenshot failed"),
            _tr("The screenshot portal did not return an image."),
        )
        return 1
    return deliver(bytes(png), argv[1])


if __name__ == "__main__":
    sys.exit(run())
