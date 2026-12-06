# Flatpak

`packaging/org.juhlabs.JuhRadialMX.yaml` builds JuhRadial MX as a Flatpak from this source tree. It is meant for [Flatpark](https://flatpark.org/) or a repository hosted by the project, not for Flathub (see the last section).

The Flatpak ships the application. It cannot grant itself access to the mouse, so there is a one-time host step (below).

## Credits

The desktop-integration side is [zany130](https://github.com/zany130)'s work from [zany130/juhradial-mx@flatpak](https://github.com/zany130/juhradial-mx/tree/flatpak), kept with its original commits: the portal helpers for the file manager and screenshots, the `juhradial-run-command` mapping, login startup through the Background portal, the Python supervisor, the XDG config paths, the bundled `wl-clipboard`/`playerctl`/`xdotool`, and the tests under `tests/test_flatpak_*.py`. The build setup (KDE 6.11 and the PyQt BaseApp, aarch64, the CI workflow, the host setup script, the permission notes) was added on top.

## What the Flatpak can and cannot do

| | |
|---|---|
| Bundled | the daemon (`juhradiald`), the Qt overlay (the radial menu), the Qt Settings app, a private `ydotoold`, `wl-clipboard`, `playerctl`, `xdotool`, PyQt6 (from the BaseApp), `cryptography`, `requests` and `zeroconf` (Flow) |
| Not bundled | the GTK Settings fallback and the niri layer-shell host (both need GTK 4 and libadwaita, which the KDE runtime does not ship) |
| Cannot do from inside the sandbox | install udev rules, load the `uinput` module, add you to a group |
| Needs the host | udev rules for `/dev/hidraw*` and `/dev/uinput` (`host-setup.sh`), a Wayland or X11 session |
| Not covered | the systemd user unit, the Hyprland window rules and the GNOME extension that `install.sh` handles |

`QtQuick.VectorImage` is missing from the PyQt6 base app's Qt; the Settings app has a stand-in for it (spot illustrations only).

Behaviour that depends on the host compositor is unchanged: KWin scripting, GNOME's cursor helper and Hyprland window rules all live on the host.

### Desktop actions without leaving the sandbox

The Flatpak does not use `flatpak-spawn` and does not ask for `org.freedesktop.Flatpak`, so it has no supported way to start host programs. That is not the same as being sealed in: the permissions below (KWin on the session bus, the X11 socket, `--device=all`) each give the app ways out of the sandbox, and each exists for a feature (see the permissions table and the paragraph under it). Treat the sandbox as packaging and tidiness, not as a security boundary.

- Screenshots use the Screenshot portal. "Files" opens a directory chooser and hands the chosen directory to the OpenURI portal, so no home or filesystem access is granted.
- Login startup uses the Background portal; only the portal's confirmed answer changes the switch. It is off by default in the Flatpak.
- Volume actions send media keys through the bundled `ydotool`, lock uses the `org.freedesktop.ScreenSaver` D-Bus call, media controls use the bundled `playerctl`.
- Custom commands run inside the sandbox. Host programs (for example `hyprctl`, a calculator or an editor) are not reachable; the preset actions for them show a notification that says so. Commands saved by an earlier setup need to be reassigned.
- The supervisor (`juhradial-mx`) accepts `--background`, `--restart-daemon`, `--restart-overlay` and `--quit`, talks to its running instance over a private socket, and refuses to start when a native JuhRadial installation owns the D-Bus name. `status`, `doctor`, `dpi`, `host`, `keypad-page` and `reload` go to `settings-qt/bridge/ctl.py`.

## Sandbox permissions

| Permission | Why |
|---|---|
| `--socket=wayland`, `--share=ipc` | overlay and Settings windows |
| `--socket=x11` | the overlay positions itself through XWayland. `--socket=fallback-x11` would not expose the X socket when Wayland is available, so the overlay would lose positioning. The Settings window runs natively on Wayland |
| `--device=all` | the GPU for the overlay, `/dev/hidraw*` (HID++), `/dev/input/event*`, `/dev/uinput` (ydotool). `--device=input` (newer Flatpak) only covers `/dev/input` and uinput, not hidraw, and there is no narrower hidraw permission, so the daemon cannot see the mouse without this. It only makes the nodes visible; the host's udev permissions still decide whether they can be opened |
| `--share=network` | Logitech Flow finds peers on the LAN and pairs with them over HTTP |
| `--own-name=org.kde.juhradialmx`, `--own-name=org.kde.juhradialmx.*` | the daemon's D-Bus name |
| `--talk-name=org.kde.KWin`, `org.kde.kglobalaccel`, `org.freedesktop.Notifications`, `org.freedesktop.UPower`, `org.kde.StatusNotifierWatcher` | cursor position and window tracking through KWin scripts, global shortcuts, notifications, battery, tray |
| `--talk-name=org.freedesktop.ScreenSaver`, `--talk-name=org.mpris.MediaPlayer2.*` | the lock action and media controls |

Not requested: any `--filesystem`, `--socket=session-bus`, `--talk-name=org.freedesktop.Flatpak`, `flatpak-spawn`. KWin reads the script file the daemon writes from `$XDG_RUNTIME_DIR/app/org.juhlabs.JuhRadialMX`, which Flatpak already shares with the host at the same path; the supervisor points `TMPDIR` there.

Honestly, what each of the powerful permissions can do and why it is there:

- `org.kde.KWin`: the daemon loads a KWin script to read the cursor position and active window. KWin scripts run in the compositor, outside the sandbox, and can call other D-Bus services on the host. Needed for cursor and window tracking on Plasma.
- `--socket=x11`: the overlay positions itself through XWayland. An X11 client can see keyboard and pointer input of other X11 clients.
- `--device=all`: Flatpak has no narrower permission for `/dev/hidraw*`. It exposes every device node the host's udev rules allow the user to open (mice, keyboards, input devices, and the GPU).

Together these mean a compromised JuhRadial could escape the sandbox. The Flatpak does not claim otherwise.

The config lives in the sandbox (`~/.var/app/org.juhlabs.JuhRadialMX/config/juhradial`), not in `~/.config/juhradial`; the overlay, Settings and Flow all use the same XDG paths (`overlay/config_paths.py`).

## One-time host setup

The daemon needs read and write access to the mouse's hidraw node and to `/dev/uinput`. On the host, once:

```bash
bash "$(flatpak info --show-location org.juhlabs.JuhRadialMX)/files/share/juhradial/host-setup.sh"
```

From a source checkout: `bash packaging/flatpak/host-setup.sh` (add `--dry-run` to print the steps first; the script needs bash). It installs `60-ydotool-uinput.rules`, `70-juhradialmx-uaccess.rules` and `99-juhradialmx.rules` into `/etc/udev/rules.d`, loads `uinput` now and at boot, and reloads udev. Reconnect the mouse, or log out and in.

Adding you to the `input` group is opt-in: `--with-input-group`. The `70-` uaccess rule already gives the logged-in user access to Logitech devices, so most people do not need it; members of `input` can read every keyboard on the machine. The script installs the rules from the Flatpak's app directory, which your own processes can write to, so it prints the SHA-256 of each file before copying; run `--dry-run` first and read what it will copy. `--uninstall` removes the rules and the `uinput` autoload again (it does not touch group membership).

On image-based systems (Bazzite, Silverblue) `/etc/udev/rules.d` and `/etc/modules-load.d` are writable and survive updates; `usermod -aG input` (with `--with-input-group`) may need the group entry copied from `/usr/lib/group` first, which `install.sh` handles and this script does not.

## Build and test

```bash
flatpak-builder --user --install-deps-from=flathub --force-clean \
    --install build packaging/org.juhlabs.JuhRadialMX.yaml
flatpak run org.juhlabs.JuhRadialMX                 # Settings, services in the background
flatpak run org.juhlabs.JuhRadialMX --background    # services only
flatpak run org.juhlabs.JuhRadialMX doctor          # status check
```

`.github/workflows/flatpak.yml` builds on every change to the manifest and runs smoke tests in the sandbox (the binaries start, the Python modules and the portal helpers import, the Settings Qt report runs, the host script finds its rules, the supervisor starts the daemon). It has no mouse, no uinput permission and no desktop session, so the overlay is not exercised there.

The portal and supervisor tests run on a private D-Bus session and need `JUH_TEST_PRIVATE_BUS=1` so they never talk to your desktop portal:

```bash
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_background.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_file_portals.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_desktop_bus.py
dbus-run-session -- env JUH_TEST_PRIVATE_BUS=1 python3 tests/test_flatpak_lifecycle.py
python3 tests/test_flatpak_commands.py
python3 tests/test_flow_xdg.py
python3 tests/test_overlay_config_paths.py
```

### Rust crates (`cargo-sources.json`)

`packaging/cargo-sources.json` is generated from `daemon/Cargo.lock` and is not committed (it is in `.gitignore`), so a Cargo.lock update never leaves it stale. CI generates it before the build. For a local build, generate it first and again after every dependency change:

```bash
git clone https://github.com/flatpak/flatpak-builder-tools
pip install aiohttp tomlkit toml
python3 flatpak-builder-tools/cargo/flatpak-cargo-generator.py daemon/Cargo.lock -o packaging/cargo-sources.json
```

CI uses flatpak-builder-tools at the commit pinned in `.github/workflows/flatpak.yml`.

### Python wheels need a manual bump

The Python wheels are pinned by URL and hash, so Dependabot and the OSV scan cannot see them: `cryptography`, `cffi` and `pycparser` in the manifest, and `requests`, `urllib3`, `zeroconf` and the others in `python-sources.json`. When a security advisory or a new release comes out for one of them, update the URL and hash by hand.

### Building a release

The manifest builds the checkout it sits in (`type: dir`). A package repository can point the `dir` sources at a release tag with `type: git` and `tag:`/`commit:` instead.

## Testing status

- CI builds the Flatpak and smoke-tests the sandbox (see above), on x86_64 and aarch64 (native arm runner).
- zany130 tested the daemon, the overlay and the KWin integration on Bazzite (KDE Plasma, Wayland) with `--socket=x11`, with an MX Master 2S and an MX 4, on their earlier KDE 6.10 build.
- Not tested: this exact merged build on real hardware or a real desktop, `host-setup.sh` outside `--dry-run`, real Flow pairing between two computers, login autostart across a logout, the real screenshot and folder dialogs.

## Flathub

This is not a Flathub submission. The Flathub requirements prohibit AI-assisted manifests, and zany130's branch notes that its manifest was AI-assisted, so it is not eligible as it stands. Domain ownership, binary dependency policy (the Python wheels), permissions and desktop-specific functionality would also need review first.
