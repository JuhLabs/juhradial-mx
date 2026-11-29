# Experimental self-contained Flatpak

This KDE/x86_64 prototype bundles the Qt/QML settings application, PyQt radial
overlay, Rust daemon and desktop helpers. It needs no separate daemon RPM,
sysext or host systemd service. The independent AppImage lives on the `appimage`
branch; no AppImage packaging is included here.

## Build

Use `flatpak-builder`, KDE Platform/SDK 6.10 and its matching
`org.freedesktop.Sdk.Extension.rust-stable` extension. From this checkout:

```sh
flatpak-builder --jobs=4 --repo=repo build-dir packaging/org.juhlabs.JuhRadialMX.yaml
flatpak build-bundle repo JuhRadialMX.flatpak org.juhlabs.JuhRadialMX master
```

The manifest builds local sources. Downloaded dependencies have pinned hashes;
Cargo uses generated offline source inputs and the lockfile. Python wheels limit
this prototype to x86_64. Qt comes from the KDE runtime. Keep build directories
outside folders managed by synchronization software.

The supervisor owns the daemon, overlay, settings and private `ydotoold` helper.
It supports `--background`, `--restart-daemon`, `--restart-overlay` and `--quit`,
uses an app-private control socket, and refuses conflicting D-Bus owners.
Input-helper communication uses a private socket with mode 0600. No host input
service is installed. Settings, overlay, profiles and Flow use the same private
XDG directories. Temporary KWin scripts use the shared app runtime directory.

## Desktop actions and permissions

- Login startup uses the Background portal. Only a confirmed portal result updates
  the switch. The desktop manages its startup entry for `juhradial-mx --background`.
- Screenshots use the Screenshot portal. Files opens a directory chooser and
  passes the chosen directory descriptor to OpenURI; no blanket home access.
- Media controls use bundled playerctl and scoped MPRIS D-Bus access. Lock uses
  the ScreenSaver service. Default volume actions send media keys through the
  bundled input helper. Keyboard/mouse actions use bundled ydotool/xdotool.
- Custom commands execute **inside the Flatpak**. There is no permission for
  `org.freedesktop.Flatpak`, no host-command service, and no host filesystem grant.
  Arbitrary host application selection/launching (including other Flatpaks) is
  unavailable. Calculator, editor and emoji application presets explain this
  limitation. Host-launch actions saved by the earlier permissive prototype must
  be reassigned. URLs and files may still use supported desktop portals.
- Flow has networking and bundled requests, zeroconf and wl-clipboard. Trust,
  pairing keys and clipboard consent share the GUI's XDG paths. This enables
  testing, but does not establish that cross-computer Flow works.

Hardware exposure still requires `--device=all`: earlier tests with only input,
USB and DRI hid hidraw/uinput. This does not grant Unix device permissions. The
existing test desktop already had device ACLs/input-group membership. KWin
scripting access and X11 access are powerful permissions too; this is not a
strong isolation boundary despite the absence of generic host execution.

## Validation (2026-11-28)

Current source includes upstream `b6fb174` (0.4.5-beta.7). Tests ran on Bazzite
using existing Flatpak tools and SDKs, without installing the new package or
interrupting the installed application.

- Release build/export succeeded; six MX Keypad protocol tests passed.
- All 14 QML smoke targets compiled/instantiated. The harness emits image-provider
  and teardown warnings; this is not a warning-free interactive UI test.
- Seven action-routing tests; three private-bus folder/screenshot portal tests;
  two private-bus media/lock tests; four Background portal/backend tests passed.
- Supervisor test passed duplicate launch, independent restarts, shutdown and
  child cleanup using stub children on a private bus.
- 38 bundled Flow tests passed, plus a real loopback HTTP pairing exchange:
  invalid pairing rejected, valid pairing accepted. Discovery was mocked.
- XDG overlay reload and Flow consent/path regressions passed.
- The private input helper started with a 0600 socket and shut down cleanly.
  No desktop input was injected by this check.
- A host-spawn probe was denied under manifest permissions.
- AppStream validation passed with a pedantic notice; desktop entry validation
  passed. These are not Flathub acceptance checks.

Portal tests use `dbus-run-session` and require `JUH_TEST_PRIVATE_BUS=1`, so they
cannot accidentally send test requests to the user's desktop portal. Run with
PyQt6/PyGObject available, for example:

```sh
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_background.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_file_portals.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_desktop_bus.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_lifecycle.py
python3 tests/test_flatpak_commands.py
python3 tests/test_flow_xdg.py
python3 tests/test_overlay_config_paths.py
```

Earlier prototype live checks established HID++ reads, Actions Ring operation,
KWin cursor/overlay round trips, settings on Wayland and XWayland, and real KDE
portal autostart enable/disable. Those are historical results, not a complete
hardware retest of this revision. The upstream nested application-picker sizing
fix is included through the upstream merge.

## Remaining limitations

- No second computer was available: real discovery, handoff, remote input and
  clipboard synchronization remain unverified. Host firewall rules, peer device
  permissions and compositor clipboard policy may block Flow. No firewall or
  host security configuration was changed. X11-only clipboard fallback needs
  xclip, which this Wayland-focused prototype does not bundle.
- Real screenshot/folder dialogs, physical media keys and lock behavior were not
  exercised in this revision; their routing/protocol tests use private services.
- No logout/login autostart test. A normal Flatpak installation discoverable by
  the desktop is needed; project-local installation roots are unsuitable.
- The overlay needs XWayland for positioning. GTK fallback settings and niri
  layer-shell support are not bundled. Clean-host hardware access, Bluetooth,
  haptics, all physical mappings and MX Keypad hardware are not fully verified.
- Some built-in host-app actions remain unsupported rather than escaping the
  sandbox. Network access does not imply native updater/self-install support.

This is not a Flathub submission. The manifest is AI-assisted; current
[Flathub requirements](https://docs.flathub.org/docs/for-app-authors/requirements)
prohibit AI-assisted manifests. Domain ownership, binary dependency policy,
permissions and desktop-specific functionality also need review before any
future submission. No approval or Flathub compatibility is claimed.
