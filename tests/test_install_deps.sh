#!/usr/bin/env bash
# install.sh, the package lists and the Rust toolchain.
#
# A Rust toolchain that is already there (#233):
# - The distro's Rust packages are asked for only when no cargo is on PATH: a
#   packaged rustup conflicts with them (pacman and zypper stop, apt removes
#   rustup to install them).
# - A rustup whose active toolchain is missing or too old gets the stable
#   toolchain for this build: no second rustup on top, no changed default.
# - Without rustup the bootstrap is what it was.
# - The C compiler the build links with is asked for by name. On Fedora and
#   openSUSE only the distro's Rust pulled it in, so a build with a cargo that
#   was already there ended with "linker `cc` not found".
#
# A package the release does not have: Debian 13 ships no ydotool (only
# trixie-backports does), and apt fails the whole transaction over one unknown
# name. It is installed where the release has it, with a warning where not.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# The functions under test, without running the installer around them.
for fn in rust_packages install_deps_fedora install_deps_arch install_deps_debian \
          install_deps_opensuse cargo_is_new_enough ensure_rust_toolchain; do
    eval "$(sed -n "/^$fn() {\$/,/^}\$/p" "$repo/install.sh")"
done
eval "$(sed -n '/^DEBIAN_QML_PKGS="/,/^DEBIAN_QML_OPTIONAL_PKGS=/p' "$repo/install.sh")"
eval "$(grep -m1 '^MIN_CARGO_MINOR=' "$repo/install.sh")"
log_info() { :; }
log_warning() { echo "$*" >> "$tmp/warnings"; }
log_error() { echo "ERROR $*"; }

# A PATH of stubs and the few tools the functions and stubs use, so the cargo
# and rustup of the machine running this test are out of the picture.
mkdir -p "$tmp/tools" "$tmp/stubs" "$tmp/rustup" "$tmp/home"
for tool in awk cut sh cat mkdir chmod; do
    ln -s "$(command -v "$tool")" "$tmp/tools/$tool"
done
export CALLS="$tmp/calls" TOOLCHAIN="$tmp/toolchain"

cat > "$tmp/stubs/sudo" <<'EOF'
#!/bin/sh
echo "$*" >> "$CALLS"
EOF
# apt-cache knows the packages named in APT_HAS and no others.
cat > "$tmp/stubs/apt-cache" <<'EOF'
#!/bin/sh
case " $APT_HAS " in *" $2 "*) exit 0 ;; esac
exit 1
EOF
# What rustup-init does, as far as the installer can tell: a new enough cargo
# in ~/.cargo/bin and the env file that puts it on PATH.
cat > "$tmp/stubs/curl" <<'EOF'
#!/bin/sh
cat <<'SCRIPT'
echo "rustup-init $*" >> "$CALLS"
mkdir -p "$HOME/.cargo/bin"
printf '#!/bin/sh\necho "cargo 1.99.0 (from rustup-init)"\n' > "$HOME/.cargo/bin/cargo"
chmod +x "$HOME/.cargo/bin/cargo"
printf 'PATH="$HOME/.cargo/bin:$PATH"\n' > "$HOME/.cargo/env"
SCRIPT
EOF
cat > "$tmp/rustup/rustup" <<'EOF'
#!/bin/sh
echo "rustup $*" >> "$CALLS"
case "$1 $2" in
    "toolchain install")
        mkdir -p "$TOOLCHAIN/bin"
        printf '#!/bin/sh\necho "cargo 1.99.0 (stable toolchain)"\n' > "$TOOLCHAIN/bin/cargo"
        chmod +x "$TOOLCHAIN/bin/cargo" ;;
    "which --toolchain")
        [ -x "$TOOLCHAIN/bin/$4" ] || exit 1
        echo "$TOOLCHAIN/bin/$4" ;;
esac
EOF
chmod +x "$tmp/stubs/sudo" "$tmp/stubs/apt-cache" "$tmp/stubs/curl" "$tmp/rustup/rustup"

# fake_cargo <dir> <version>: a cargo that is not rustup's proxy. An empty
# version is a rustup proxy with no default toolchain: it only prints an error.
fake_cargo() {
    mkdir -p "$1"
    if [ -n "$2" ]; then
        printf '#!/bin/sh\necho "cargo %s (stub)"\n' "$2" > "$1/cargo"
    else
        printf '#!/bin/sh\necho "error: rustup could not choose a version of cargo to run" >&2\nexit 1\n' > "$1/cargo"
    fi
    chmod +x "$1/cargo"
}
fake_cargo "$tmp/cargo-new" 1.99.0
fake_cargo "$tmp/cargo-old" 1.75.0
fake_cargo "$tmp/cargo-broken" ""
base="$tmp/stubs:$tmp/tools"

# ── The package lists ────────────────────────────────────────────────
# deps <family> <PATH> prints what the package manager was asked for, run as
# the installer runs it (set -e only).
deps() {
    : > "$CALLS"
    : > "$tmp/warnings"
    (
        set -e +u +o pipefail
        export PATH="$2"
        "install_deps_$1" > /dev/null
    )
    cat "$CALLS"
}
while read -r family manager compiler names; do
    without="$(deps "$family" "$base")"
    with="$(deps "$family" "$tmp/cargo-new:$base")"
    grep -q "^$manager " <<< "$without" || fail "$family: $manager was not called: $without"
    grep -q " $names " <<< "$without" || fail "$family: no cargo on PATH, but '$names' was not asked for: $without"
    if grep -qwE 'rust|rustc|cargo' <<< "$with"; then
        fail "$family: a cargo is on PATH, and the package manager was still asked for Rust: $with"
    fi
    [ "${without/ $names / }" = "$with" ] || fail "$family: more than the Rust packages changed: $with"
    # A rustup with no default toolchain still owns the cargo on PATH.
    broken="$(deps "$family" "$tmp/cargo-broken:$base")"
    [ "$broken" = "$with" ] || fail "$family: a cargo without a toolchain was not left alone: $broken"
    grep -qw -- "$compiler" <<< "$with" \
        || fail "$family: a cargo is on PATH, and no C compiler ($compiler) was asked for: $with"
done <<'EOF'
fedora dnf gcc rust cargo
arch pacman base-devel rust
debian apt-get build-essential rustc cargo
opensuse zypper gcc rust cargo
EOF

# ── A package the release does not have ──────────────────────────────
out="$(APT_HAS="ydotool" deps debian "$base")"
grep -qw ydotool <<< "$out" || fail "debian: the release has ydotool, and it was not installed: $out"
[ ! -s "$tmp/warnings" ] || fail "debian: a warning although ydotool is available: $(cat "$tmp/warnings")"
out="$(APT_HAS="" deps debian "$base")"
if grep -qw ydotool <<< "$out"; then
    fail "debian: apt was asked for ydotool, which this release does not have: $out"
fi
grep -q 'trixie-backports' "$tmp/warnings" || fail "debian: no word on where ydotool comes from: $(cat "$tmp/warnings")"
grep -q '^apt-get install -y .*libhidapi-dev' <<< "$out" || fail "debian: the other packages were not installed: $out"

# ── The toolchain ────────────────────────────────────────────────────
# toolchain <PATH> runs ensure_rust_toolchain and prints the cargo the build
# would then use.
toolchain() {
    : > "$CALLS"
    rm -rf "$TOOLCHAIN" "$tmp/home/.cargo"
    (
        set -e +u +o pipefail
        export PATH="$1" HOME="$tmp/home"
        ensure_rust_toolchain > /dev/null
        cargo --version
    )
}

# A cargo that is new enough: nothing is installed.
out="$(toolchain "$tmp/cargo-new:$tmp/rustup:$base")"
grep -q '^cargo 1.99.0 (stub)$' <<< "$out" || fail "new cargo: the build would not use it: $out"
[ ! -s "$CALLS" ] || fail "new cargo: something was installed: $(cat "$CALLS")"

# rustup is there, its cargo is too old or has no toolchain: stable through
# rustup, used for this build, and the default is not touched.
for kind in old broken; do
    out="$(toolchain "$tmp/cargo-$kind:$tmp/rustup:$base")"
    grep -q '^rustup toolchain install stable --profile minimal$' "$CALLS" \
        || fail "$kind cargo with rustup: rustup was not asked for stable: $(cat "$CALLS")"
    if grep -q '^rustup-init' "$CALLS"; then fail "$kind cargo with rustup: a second rustup was installed"; fi
    if grep -q '^rustup default' "$CALLS"; then fail "$kind cargo with rustup: the default toolchain was changed"; fi
    grep -q '^cargo 1.99.0 (stable toolchain)$' <<< "$out" \
        || fail "$kind cargo with rustup: the build would not use the stable toolchain: $out"
done

# No rustup: the bootstrap, for a missing cargo and for one that is too old.
for path in "$base" "$tmp/cargo-old:$base"; do
    out="$(toolchain "$path")"
    grep -q '^rustup-init -y --default-toolchain stable --profile minimal$' "$CALLS" \
        || fail "no rustup ($path): rustup-init was not run: $(cat "$CALLS")"
    grep -q '^cargo 1.99.0 (from rustup-init)$' <<< "$out" \
        || fail "no rustup ($path): the build would not use the bootstrapped cargo: $out"
done

echo "PASS: install.sh package lists and Rust toolchain"
