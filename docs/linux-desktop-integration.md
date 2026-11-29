# Linux desktop integration

This work is independent of distribution and package format. It changes no
manifests, installers, service units or package permissions, and adds no runtime
dependency. PyGObject was already used by the screenshot helper; it remains
optional for that action because native screenshot commands are fallback options.

## Configuration and data

The overlay, GTK configuration/profile/macro storage and Flow use shared XDG
paths. The Qt bridge validates the same base directories. Empty or relative
XDG values are ignored in favor of the standard defaults, following the
[XDG Base Directory specification](https://specifications.freedesktop.org/basedir/latest/).

- Configuration: `$XDG_CONFIG_HOME/juhradial`, default `~/.config/juhradial`.
- Flow data: `$XDG_DATA_HOME/juhradialmx`, default `~/.local/share/juhradialmx`.
- Qt update cache follows `$XDG_CACHE_HOME`, default `~/.cache`.
- Icon fallback search uses `$XDG_DATA_HOME` followed by absolute entries in
  `$XDG_DATA_DIRS`, whose default is `/usr/local/share:/usr/share`.

Default installations keep their existing filenames, directory names and JSON
schemas. Existing custom actions are not rewritten. The daemon already uses
XDG-aware configuration paths; the overlay now agrees with it.

If you previously set custom XDG directories, older overlay/Flow versions may
have left files under the default directories instead. Back those up and merge
any desired profiles, Flow keys and pairing data into your selected XDG
locations before testing. This change does not silently move, overwrite or
import keys/approvals from another configuration. Explicitly selected XDG roots
remain isolated. Keep the GUI, overlay and daemon in the same environment.

## Screenshots and file access

The bare built-in screenshot commands use the
[Screenshot portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Screenshot.html)
first. The helper keeps its bus connection alive until a response, unsubscribes
and cleans up its timer, and requests closure on timeout. It supports alternate
request handles returned by older implementations.

If PyGObject, the session bus or the portal interface is unavailable, an installed
native screenshot tool is used. Cancellation, permission denial and capture
failure are final: they do not open another tool or bypass the portal decision.
A configured command with arguments (other than a recognized built-in), an
absolute executable path or a custom script is preserved verbatim. A bare
built-in's native tool remains its first fallback. No shell is used by the
fallback runner.

The Qt settings file picker already uses `QtQuick.Dialogs.FileDialog`; keep that
native/platform integration so supported desktop themes can supply portal-backed
pickers. Do not replace native file access with an extra folder-choice dialog.
Opening the plugins folder uses Qt's default-application API and a properly
encoded local-file URL, rather than assuming an `xdg-open` executable. Failure
is reported in the UI. This does not guarantee a portal backend on every Qt
platform theme, nor change the explicit user-selected file manager action.

## Scope and validation

The XDG edits were extracted from the earlier packaging work, without its
launcher, host-command handling, autostart conditions or dependencies. Existing
native login startup and custom application launching remain unchanged.
KWin positioning and low-level hardware/input integration are also unchanged;
there is no claim that portals replace every compositor or hardware API.

Validated on 2026-11-28 against upstream `b6fb174`:

- 65 tests plus 7 subtests passed, covering existing Flow/backend/settings
  regressions, XDG defaults/overrides, icon lookup, encoded folder URLs,
  configuration reloads and screenshot routing/fallback decisions.
- Three private-bus screenshot protocol tests passed, covering immediate
  replies, alternate handles, cancellation, failure, unavailable and denied
  portals. They cannot replace an existing desktop portal.
- All 14 QML smoke targets instantiated; the existing harness still emits
  image-provider/teardown warnings.

Tests used temporary configuration and a private session bus. They did not
capture the real desktop, restart the installed app or alter its configuration.
Interactive capture across multiple desktop environments and the GTK UI were
not manually exercised. No native daemon rebuild was needed: Rust is unchanged.

Run the new tests with the project's Python/Qt/GI dependencies and pytest:

```sh
QT_QPA_PLATFORM=offscreen python3 -m pytest -q \
  tests/test_xdg_paths.py tests/test_xdg_desktop_backend.py \
  tests/test_flow_xdg.py tests/test_overlay_config_paths.py \
  tests/test_desktop_screenshot.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_screenshot_portal_bus.py
```
