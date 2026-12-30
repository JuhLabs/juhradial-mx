#!/bin/bash
# JuhRadial MX: one-time host setup for the Flatpak.
#
# A Flatpak cannot install udev rules, load kernel modules or change group
# membership, and the daemon needs all three: read/write access to the mouse's
# /dev/hidraw* node and to /dev/uinput. Run this once on the host, not inside
# the sandbox. It is the same set of steps install.sh does for the native
# install, without the files, services and desktop entries.
#
#   bash "$(flatpak info --show-location org.juhlabs.JuhRadialMX)/files/share/juhradial/host-setup.sh"
#   bash packaging/flatpak/host-setup.sh --dry-run     (from a source checkout)
#
# Options:
#   --dry-run     print what would be done, change nothing
#   --with-input-group
#                 also add your user to the "input" group (off by default, see below)
#   --uninstall   remove what this script installed (rules, uinput autoload); group
#                 membership is left alone
#   --rules DIR   take the udev rules from DIR instead of auto-detecting them

set -eu

dry=0
rules_dir=""
with_input_group=0
uninstall=0
while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) dry=1 ;;
        --with-input-group) with_input_group=1 ;;
        --uninstall) uninstall=1 ;;
        --rules) rules_dir="${2:?--rules needs a directory}"; shift ;;
        -h|--help) sed -n '2,/^set -eu/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
    shift
done

if [ -n "${FLATPAK_ID:-}" ]; then
    echo "This runs on the host, not inside the Flatpak sandbox." >&2
    exit 1
fi

run() {
    if [ "$dry" = 1 ]; then
        echo "+ $*"
    else
        "$@"
    fi
}
priv=""
[ "$(id -u)" = 0 ] || priv="sudo"

user="${SUDO_USER:-${USER:-$(id -un)}}"

if [ "$uninstall" = 1 ]; then
    for rule in 60-ydotool-uinput.rules 70-juhradialmx-uaccess.rules 99-juhradialmx.rules; do
        run $priv rm -f "/etc/udev/rules.d/$rule"
    done
    run $priv rm -f /etc/modules-load.d/juhradial-uinput.conf
    run $priv udevadm control --reload-rules
    run $priv udevadm trigger --action=add --subsystem-match=hidraw --subsystem-match=input --subsystem-match=misc
    echo "Removed the JuhRadial MX udev rules and the uinput autoload. If you used --with-input-group, leave the group yourself: sudo gpasswd -d $user input"
    exit 0
fi

here="$(cd "$(dirname "$0")" && pwd)"
if [ -z "$rules_dir" ]; then
    for candidate in "$here/udev" "$here/../udev"; do
        if [ -f "$candidate/99-juhradialmx.rules" ]; then
            rules_dir="$candidate"
            break
        fi
    done
fi
if [ -z "$rules_dir" ] || [ ! -f "$rules_dir/99-juhradialmx.rules" ]; then
    echo "Could not find the udev rules. Pass --rules DIR (packaging/udev in the source tree)." >&2
    exit 1
fi


# Show exactly what is about to be installed as root: the rules come from the
# app directory, which your own processes can write to.
for rule in 60-ydotool-uinput.rules 70-juhradialmx-uaccess.rules 99-juhradialmx.rules; do
    printf '%s  %s\n' "$(sha256sum "$rules_dir/$rule" | cut -d' ' -f1)" "$rules_dir/$rule"
done

for rule in 60-ydotool-uinput.rules 70-juhradialmx-uaccess.rules 99-juhradialmx.rules; do
    run $priv install -Dm644 "$rules_dir/$rule" "/etc/udev/rules.d/$rule"
done

# /dev/uinput must exist at boot and now.
if [ "$dry" = 1 ]; then
    echo "+ echo uinput | $priv tee /etc/modules-load.d/juhradial-uinput.conf"
else
    echo uinput | $priv tee /etc/modules-load.d/juhradial-uinput.conf >/dev/null
fi
run $priv modprobe uinput

run $priv udevadm control --reload-rules
run $priv udevadm trigger --action=add --subsystem-match=hidraw --subsystem-match=input --subsystem-match=misc

# 99-juhradialmx.rules grants hidraw to group "input". The 70-... uaccess rule
# already covers Logitech devices for the logged-in user, so the group is only
# needed for devices of other makers (macro recording) and for sessions without
# logind. Members of "input" can read every keyboard on the machine, and the
# Flatpak has --device=all, so this is opt-in: pass --with-input-group.
if [ "$with_input_group" = 1 ]; then
    if ! getent group input >/dev/null 2>&1; then
        run $priv groupadd input
    fi
    if ! id -nG "$user" | grep -qw input; then
        run $priv usermod -aG input "$user"
        echo "Added $user to the input group: log out and back in for it to apply."
    fi
else
    echo "Skipped the input group (Logitech devices work through the uaccess rule). Re-run with --with-input-group if you need it."
fi

echo "Done. Reconnect the mouse (or log out and in), then start JuhRadial MX."
