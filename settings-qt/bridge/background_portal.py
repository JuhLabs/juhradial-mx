"""Background portal client, isolated from Qt's event loop in a helper process.

Print exactly one JSON result. The caller must persist only the portal's
confirmed result, never the requested value. No host files are written here.
"""
import json
import sys
import uuid

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

SERVICE = "org.freedesktop.portal.Desktop"
OBJECT = "/org/freedesktop/portal/desktop"
REQUEST = "org.freedesktop.portal.Request"


def request_autostart(enabled):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    loop = GLib.MainLoop()
    token = "juhradial_" + uuid.uuid4().hex
    sender = bus.get_unique_name()[1:].replace(".", "_")
    state = {"path": f"{OBJECT}/request/{sender}/{token}", "result": None}

    def finish(result):
        if state["result"] is None:
            state["result"] = result
            loop.quit()

    def response(_bus, _sender, _path, _interface, _signal, parameters):
        code, results = parameters.unpack()
        if code != 0:
            finish({"error": "The desktop cancelled or denied the startup request.", "response": code})
        elif not isinstance(results.get("autostart"), bool):
            finish({"error": "The desktop did not return an autostart result."})
        else:
            finish({"autostart": results["autostart"],
                    "background": bool(results.get("background", False))})

    def subscribe(path):
        return bus.signal_subscribe(SERVICE, REQUEST, "Response", path, None,
                                    Gio.DBusSignalFlags.NONE, response)

    # Subscribe before calling: a previously granted request can reply immediately.
    subscription = [subscribe(state["path"])]

    def requested(connection, result):
        try:
            path, = connection.call_finish(result).unpack()
            if path != state["path"] and state["result"] is None:
                bus.signal_unsubscribe(subscription[0])
                state["path"] = path
                subscription[0] = subscribe(path)
        except GLib.Error as error:
            finish({"error": str(error)})

    def timed_out():
        bus.call(SERVICE, state["path"], REQUEST, "Close", None, None,
                 Gio.DBusCallFlags.NONE, 3000, None, None)
        finish({"error": "The desktop startup request timed out."})
        return GLib.SOURCE_REMOVE

    options = {
        "handle_token": GLib.Variant("s", token),
        "reason": GLib.Variant("s", "Keep your mouse controls and radial menu available after login."),
        "autostart": GLib.Variant("b", bool(enabled)),
        "commandline": GLib.Variant("as", ["juhradial-mx", "--background"]),
        "dbus-activatable": GLib.Variant("b", False),
    }
    timer = GLib.timeout_add_seconds(120, timed_out)
    bus.call(SERVICE, OBJECT, "org.freedesktop.portal.Background", "RequestBackground",
             GLib.Variant("(sa{sv})", ("", options)), GLib.VariantType.new("(o)"),
             Gio.DBusCallFlags.NONE, 10000, None, requested)
    try:
        loop.run()
    finally:
        bus.signal_unsubscribe(subscription[0])
        # A fired timeout has already removed itself.
        if GLib.MainContext.default().find_source_by_id(timer):
            GLib.source_remove(timer)
    return state["result"]


if __name__ == "__main__":
    try:
        if len(sys.argv) != 2 or sys.argv[1] not in ("enable", "disable"):
            raise ValueError("Expected enable or disable")
        result = request_autostart(sys.argv[1] == "enable")
    except Exception as error:
        result = {"error": str(error)}
    print(json.dumps(result), flush=True)
    sys.exit(1 if "error" in result else 0)
