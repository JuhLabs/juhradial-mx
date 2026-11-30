# Linux desktop integration

This work is independent of distribution and package format. It changes no
manifests, installers, service units or package permissions, and adds no runtime
dependency. PyGObject was already used by the screenshot helper; it remains
optional for desktop actions because native commands are fallback options.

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
platform theme, nor change custom file manager commands.

## Files action

Built-in Files presets (`dolphin`, `nautilus`, `cosmic-files`, `xdg-open ~`)
open the home folder through
[`org.freedesktop.FileManager1.ShowFolders`](https://www.freedesktop.org/wiki/Specifications/file-manager-interface/).
This is a D-Bus interface, not an XDG portal. The shared entry point is
`overlay/portal_open_folder.py`; the name is retained for packaging compatibility.
It never displays a folder picker. Custom commands, including explicit paths
or additional arguments, retain their existing semantics. Routing happens at
load time without rewriting the user's config or per-app profiles, including
when no configuration has been saved yet.

When the interface or optional GI dependency is unavailable, native execution
tries `xdg-open` and then the original native preset with the home directory.
Commands use argument lists rather than a shell. Denial, timeout and other
service failures are final, avoiding duplicate windows or bypassing decisions.
Flatpak/Snap execution never attempts these native command fallbacks. Failure
returns a nonzero exit status and diagnostic on stderr; whether the launcher
shows that diagnostic depends on the package's action runner.

FileManager1 opens a URI in the **file manager's** filesystem namespace. It
does not require this process to stat or read the directory, does not grant
sandbox access to its contents, and does not translate private sandbox paths
into host paths. The Files preset asks for home; callers passing other paths
must supply host-visible paths. A private `/tmp` directory or a document-portal
path must not be assumed to refer to the same directory on the host.

The service that owns FileManager1 handles the request. With multiple file
managers installed it is not guaranteed to match the `inode/directory` default;
`xdg-open` is only used when FileManager1 is unavailable. Users who need a
specific application can retain an explicit custom command with arguments.

The [OpenURI portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.OpenURI.html)
was considered: `OpenDirectory` opens the *containing* directory of an FD, and
`OpenFile` accepts a directory FD but requires filesystem access to that directory.
Neither is a general replacement for opening the host home folder from a
restricted sandbox. `OpenURI` itself rejects `file://` URIs. No picker or dummy
file is used to work around these differences.

## Coordination with Flatpak PR #215

Audited against `harshbhx/juhradial-mx` commit `c0fa029` in
[PR #215](https://github.com/JuhLabs/juhradial-mx/pull/215), based on upstream
`b6fb174`. That PR retains the earlier packaging commits and authorship and
explicitly anticipates this shared upstream work. This branch retains its two
published XDG/screenshot commits and adds focused follow-ups; it does not
rewrite or import the Flatpak branch.

A non-mutating `git merge-tree --write-tree HEAD origin/pr-215` preview found
17 conflicting paths, so the overlap does **not** disappear automatically:

- `overlay/config_paths.py` and all eight changed `overlay/flow/` modules:
  retain the shared absolute-XDG validation and paths from this branch. Most
  Flow conflicts are redundant import lists in the older packaging extraction.
- `overlay/i18n.py`, `juhradial-overlay.py`, `overlay_actions.py`,
  `overlay_tray.py`, `themes.py`: reconcile shared path imports. In the overlay
  and actions files, retain #215's sandbox command dispatch, emoji handling,
  and interpreter selection alongside the new desktop action resolvers.
- `overlay/portal_open_folder.py`: retain ShowFolders, replacing the earlier
  picker implementation. #215's manifest must separately permit FileManager1
  before its restricted sandbox can use this helper; this PR adds no permission.
- `tests/test_flow_xdg.py`, `tests/test_overlay_config_paths.py`: keep the
  isolated shared tests; preserve #215's separate Flatpak tests and revise
  picker-specific assertions to match the new file-manager behavior.

`settings-qt/bridge/backend.py` merges automatically in the preview, but still
requires semantic review: retain this branch's XDG/cache/icon and folder URL
handling together with #215's Background portal and restricted application UI.
The screenshot helper changes are shared here; the Flatpak runner should keep
using portal-only invocation without native fallback arguments.

Preferred order: merge this PR into master first, then have #215's author
rebase or merge updated master into their branch and resolve the overlaps above.
A merge preserves their published history if they prefer not to rebase. Do not
blindly drop whole mixed packaging commits: they also contain launcher, daemon
hooks and other Flatpak functionality. Re-run both shared and Flatpak tests and
the Flatpak build after integration. Host-app picker opt-in, host execution,
manifest permissions, launchers and autostart remain in #215's scope.

## Scope and validation

No manifests, installers, service units, native login startup, daemon Rust code,
hardware handling or KWin positioning are changed by this PR.

Validated on 2026-11-29 against upstream `b6fb174`:

- 215 pytest tests passed in the existing Fedora development container, with
  temporary XDG config/data/cache roots and `QT_QPA_PLATFORM=offscreen`.
  Coverage includes XDG defaults/invalid values/overrides, Flow/backend,
  configuration reloads/profiles, desktop routing, screenshot fallback,
  file-manager fallback/denial/sandbox behavior, icon styles, Qt/GTK i18n,
  app icon picker, settings startup, QML smoke, macros, tray and plugin UI.
- Four private-bus test methods passed (one FileManager1, three Screenshot),
  with real GI/D-Bus serialization: encoded URIs/startup IDs, successful and
  unavailable/denied file-manager calls; screenshot immediate/alternate
  responses, cancellation and errors. Private sessions do not replace desktop
  services. Host GI emitted dependency deprecation warnings.
- Live Bazzite KDE Plasma Wayland: the helper returned success, and Dolphin
  26.08.3's `isUrlOpen` returned true for the exact folder URI containing spaces,
  `#` and an accented character. Dolphin reported its platform as Wayland;
  the native directory default was `org.kde.dolphin.desktop`.
- `git diff --check` passed. Fork master matched upstream `b6fb174`; neither
  branch was changed. The #215 merge preview changed no working tree or branch.

No GNOME, COSMIC or Xfce session was available for interactive testing. Private
bus tests validate the protocol, not those desktops' integration. Interactive
screenshot capture, Flatpak permissions/build, a full app/hardware smoke test,
and Flow between two machines were not exercised in this validation. The
installed JuhRadial app was not replaced or restarted. Rust is unchanged, so
`make test`/`cargo clippy` were not run.

Run the core new tests with the project's Python/Qt/GI dependencies and pytest,
using temporary XDG config/data/cache directories:

```sh
QT_QPA_PLATFORM=offscreen python3 -m pytest -q \
  tests/test_xdg_paths.py tests/test_xdg_desktop_backend.py \
  tests/test_flow_xdg.py tests/test_overlay_config_paths.py \
  tests/test_desktop_screenshot.py tests/test_desktop_file_manager.py

dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_screenshot_portal_bus.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_file_manager_bus.py
```
