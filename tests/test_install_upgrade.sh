#!/usr/bin/env bash
# install.sh run again over an existing install, which is what every existing
# user does to upgrade: afterwards the share directory holds what a fresh
# install of the same tree holds. `cp -r overlay/flow $SHARE_DIR/flow` used to
# copy INTO the directory left by the first install, so the new Flow files
# landed in flow/flow and the module the overlay imports stayed at the version
# of the first install.
# Runs the real installer against scratch HOMEs (user mode) with stubbed sudo,
# systemctl, udevadm and modprobe, as test_install_user.sh does.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A copy of the tree with a stand-in prebuilt daemon (no Rust build here).
mkdir -p "$tmp/tree"
tar -C "$repo" --exclude=./.git --exclude=./daemon/target --exclude=__pycache__ \
    --exclude=./settings-qt/.venv -cf - . | tar -C "$tmp/tree" -xf -
mkdir -p "$tmp/tree/daemon/target/release"
printf '#!/bin/sh\necho "juhradiald 0.0.0-test"\n' > "$tmp/tree/daemon/target/release/juhradiald"
chmod +x "$tmp/tree/daemon/target/release/juhradiald"

mkdir -p "$tmp/stubs"
for tool in sudo systemctl udevadm modprobe; do
    printf '#!/bin/sh\nexit 0\n' > "$tmp/stubs/$tool"
    chmod +x "$tmp/stubs/$tool"
done
# The overlay restart must never reach a real process: pgrep answers from a
# flag file, and systemctl writes down what it was asked and answers
# "is-active" for the overlay's autostart unit from a second flag file.
printf '#!/bin/sh\n[ -e "%s/overlay-running" ]\n' "$tmp" > "$tmp/stubs/pgrep"
printf '#!/bin/sh\necho "systemctl $*" >> "%s/calls.log"\ncase "$*" in\n    *is-active*autostart.service*) [ -e "%s/unit-active" ] ;;\n    *show*ControlGroup*) echo /app.slice/menu.service ;;\n    *) exit 0 ;;\nesac\n' "$tmp" "$tmp" > "$tmp/stubs/systemctl"
# What runs inside the overlay's unit: the unit's process list (a stand-in for
# its cgroup.procs) and a ps that knows those processes.
printf '#!/bin/sh\nfor pid in "$@"; do :; done\ncat "%s/ps/$pid" 2> /dev/null\n' "$tmp" > "$tmp/stubs/ps"
chmod +x "$tmp/stubs/pgrep" "$tmp/stubs/systemctl" "$tmp/stubs/ps"
restarted() { grep -q 'systemctl --user restart app-juhradial.x2dmx@autostart.service' "$tmp/calls.log"; }
# unit_runs <home> [program ...]: the launcher, the overlay and the programs
# named are what the overlay's unit holds.
unit_runs() {
    local home="$1" pid=100; shift
    rm -rf "$tmp/ps" "$tmp/cgroup"; mkdir -p "$tmp/ps" "$tmp/cgroup/app.slice/menu.service"
    for args in "/bin/bash $home/.local/bin/juhradial-mx" "python3 $home/.local/share/juhradial/juhradial-overlay.py" "$@"; do
        pid=$((pid + 1)); echo "$args" > "$tmp/ps/$pid"; echo "$pid" >> "$tmp/cgroup/app.slice/menu.service/cgroup.procs"
    done
}

# install <home> <label>: the installer in user mode, from the scratch tree.
install() {
    mkdir -p "$1"
    : > "$tmp/calls.log"
    HOME="$1" XDG_DATA_HOME="" XDG_CONFIG_HOME="" XDG_CURRENT_DESKTOP=KDE \
        PATH="$tmp/stubs:$PATH" JUHRADIAL_LOCAL_TREE="$tmp/tree" JUHRADIAL_CGROUP_ROOT="$tmp/cgroup" \
        bash "$repo/install.sh" --user --yes > "$tmp/$2.log" 2>&1 \
        || { cat "$tmp/$2.log" >&2; fail "installer exited non-zero ($2)"; }
}

touch "$tmp/overlay-running" "$tmp/unit-active"
unit_runs "$tmp/home"
install "$tmp/home" first
share="$tmp/home/.local/share/juhradial"
[ -f "$share/flow/__init__.py" ] || fail "Flow module not installed"
! restarted || fail "a fresh install restarted the overlay"

# The next release changes one Flow file, adds one and drops one.
echo '# changed in the next release' >> "$tmp/tree/overlay/flow/constants.py"
echo '# new in the next release' > "$tmp/tree/overlay/flow/added_later.py"
rm "$tmp/tree/overlay/flow/keys.py"

install "$tmp/home" upgrade
grep -q 'Upgrade' "$tmp/upgrade.log" || fail "the second run was not an upgrade"

# The overlay that was running holds the old code: its autostart unit is
# restarted, so the new menu is live without a new login.
restarted || fail "a running overlay is not restarted on upgrade"
grep -q 'Radial menu restarted' "$tmp/upgrade.log" || fail "the upgrade does not say the menu was restarted"
[ ! -e "$share/flow/flow" ] || fail "Flow module copied into flow/flow on upgrade"
cmp -s "$tmp/tree/overlay/flow/constants.py" "$share/flow/constants.py" || fail "a changed Flow file is not updated on upgrade"
[ -f "$share/flow/added_later.py" ] || fail "a new Flow file is missing after upgrade"
[ ! -e "$share/flow/keys.py" ] || fail "a Flow file the release dropped is still installed"

# No overlay running: nothing to restart. An overlay the desktop started some
# other way (its autostart unit is not running): left alone, and the user is
# told that a new login loads the new menu.
rm "$tmp/overlay-running"
install "$tmp/home" upgrade-idle
! restarted || fail "an upgrade with no overlay running restarted the autostart unit"
! grep -q 'radial menu still runs the old version' "$tmp/upgrade-idle.log" || fail "an upgrade with no overlay running asks for a new login"
touch "$tmp/overlay-running"; rm "$tmp/unit-active"
install "$tmp/home" upgrade-other
! restarted || fail "an overlay outside the autostart unit was restarted through it"
grep -q 'radial menu still runs the old version' "$tmp/upgrade-other.log" || fail "an overlay that is left running the old code is not mentioned"

# A program started from the radial menu runs inside the overlay's unit. A
# unit restart would close it, so the unit is left alone and the user is told.
touch "$tmp/unit-active"
unit_runs "$tmp/home" "/usr/bin/dolphin --new-window"
install "$tmp/home" upgrade-with-a-program
! restarted || fail "the overlay's unit was restarted although a program started from the menu runs in it"
grep -q 'radial menu still runs the old version' "$tmp/upgrade-with-a-program.log" || fail "an overlay left running next to a program from the menu is not mentioned"
# What the unit holds cannot be read (no cgroup v2 here): left alone as well.
rm -rf "$tmp/cgroup"
install "$tmp/home" upgrade-unreadable
! restarted || fail "the overlay's unit was restarted without knowing what else runs in it"
# Every way of not being sure leaves the unit alone: a process ps says nothing
# about although it is alive (this shell), a command line that only mentions
# the launcher, a child group, an empty list.
unit_runs "$tmp/home"; echo "$$" >> "$tmp/cgroup/app.slice/menu.service/cgroup.procs"
install "$tmp/home" upgrade-unknown-process
! restarted || fail "the unit was restarted although ps knows nothing about a live process in it"
unit_runs "$tmp/home" "vim $tmp/home/.local/bin/juhradial-mx"
install "$tmp/home" upgrade-path-mentioned
! restarted || fail "the unit was restarted although an editor with the launcher's path open runs in it"
unit_runs "$tmp/home"; mkdir "$tmp/cgroup/app.slice/menu.service/child.scope"
install "$tmp/home" upgrade-child-group
! restarted || fail "the unit was restarted although it has a child group"
unit_runs "$tmp/home"; : > "$tmp/cgroup/app.slice/menu.service/cgroup.procs"
install "$tmp/home" upgrade-empty-list
! restarted || fail "the unit was restarted although its process list is empty"
# The menu's own helpers (the layer-shell host, Settings) are part of it, and
# a process that has ended since the list was read is no reason to hold back.
(:) & gone=$!; wait "$gone"
unit_runs "$tmp/home" "/usr/bin/python3 $tmp/home/.local/share/juhradial/overlay_layer_shell.py --host" \
    "python3 $tmp/home/.local/share/juhradial/settings-qt/main.py"
echo "$gone" >> "$tmp/cgroup/app.slice/menu.service/cgroup.procs"
install "$tmp/home" upgrade-with-helpers
restarted || fail "the unit was not restarted although it holds only the menu and its own helpers"
unit_runs "$tmp/home"

# An upgrade ends where a fresh install of the same tree ends.
install "$tmp/fresh" fresh
diff -r "$share" "$tmp/fresh/.local/share/juhradial" > "$tmp/diff.txt" \
    || { head -20 "$tmp/diff.txt" >&2; fail "share directory differs between an upgrade and a fresh install"; }
echo "PASS: install.sh upgrade leaves the share directory as a fresh install does"
