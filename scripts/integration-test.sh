#!/usr/bin/env bash
# Live AT-SPI test in a PRIVATE session: dbus-run-session (own session bus,
# own at-spi-bus-launcher via D-Bus activation), Xvfb, a GTK3 window, and an
# in-memory GSettings backend so the launcher never writes the user's dconf
# (it persists IsEnabled as toolkit-accessibility). The host session bus and
# its IsEnabled are never touched.
# Needs: dbus-run-session, at-spi2-core, Xvfb, python3-gi + GTK3 typelibs.
set -euo pipefail
cd "$(dirname "$0")/.."

for tool in dbus-run-session Xvfb python3; do
    command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 2; }
done

export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
cargo test --locked --test live_bus --no-run

tmp="$(mktemp -d)"
xvfb_pid=""
cleanup() {
    [ -n "$xvfb_pid" ] && kill "$xvfb_pid" 2>/dev/null || true
    chmod -R u+rwx "$tmp" 2>/dev/null || true
    rm -rf "$tmp"
}
trap cleanup EXIT
mkdir -p "$tmp/home" "$tmp/state" "$tmp/config" "$tmp/cache" "$tmp/data" "$tmp/run"
chmod 700 "$tmp/run"

Xvfb -displayfd 3 -screen 0 1280x800x24 -nolisten tcp 3>"$tmp/display" 2>"$tmp/xvfb.log" &
xvfb_pid=$!
for _ in $(seq 50); do [ -s "$tmp/display" ] && break; sleep 0.1; done
[ -s "$tmp/display" ] || { cat "$tmp/xvfb.log" >&2; exit 1; }
display=":$(tr -d '\n' <"$tmp/display")"

env -u AT_SPI_BUS_ADDRESS -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
    HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" \
    XDG_DATA_HOME="$tmp/data" XDG_STATE_HOME="$tmp/state" XDG_RUNTIME_DIR="$tmp/run" \
    GSETTINGS_BACKEND=memory GIO_USE_VFS=local GVFS_DISABLE_FUSE=1 GDK_BACKEND=x11 DISPLAY="$display" NO_AT_BRIDGE=0 \
    dbus-run-session -- bash -c '
        export CU_ATSPI_LIVE=1 CU_ATSPI_PRIVATE_BUS="$DBUS_SESSION_BUS_ADDRESS"
        # Without a systemd user manager, a dbus-broker based a11y bus cannot
        # activate the registry; start it ourselves (it activates org.a11y.Bus).
        for r in /usr/lib/at-spi2-registryd /usr/libexec/at-spi2-registryd \
                 /usr/lib/at-spi2-core/at-spi2-registryd; do
            if [ -x "$r" ]; then "$r" 2>/dev/null & break; fi
        done
        sleep 1
        cargo test --locked --test live_bus -- --ignored --nocapture --test-threads=1
    '
