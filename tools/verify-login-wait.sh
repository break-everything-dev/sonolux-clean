#!/usr/bin/env bash
# Verify `sonolux daemon --wait-for-display`, the start the systemd unit uses,
# with the real daemon, a private D-Bus session bus and a stand-in for the
# systemd user manager (crates/sonolux/examples/fake_systemd.rs: a real user
# manager cannot run in a test container).
#
# It replays a login where graphical-session.target comes before the desktop
# has told systemd its display: the daemon starts with no WAYLAND_DISPLAY or
# DISPLAY, must wait (alive, not answering, its unit status saying why)
# through unrelated jobs, and must start on the display once the "desktop"
# publishes it (SetEnvironment) and finishes a job (StartUnit) - in the same
# process, which systemd watches. Then the same on X11 (Xvfb), the cases
# where no waiting is needed or possible, and a lost manager.
#
# Needs: dbus-daemon, busctl, sway (headless), Xvfb, python3.
#   cargo build -p sonolux --bin sonolux --example fake_systemd
#   tools/verify-login-wait.sh
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
BIN=${SONOLUX:-$TARGET/debug/sonolux}
FAKE=$TARGET/debug/examples/fake_systemd
OUT=${OUT:-$(mktemp -d /tmp/sonolux-login-XXXX)}
mkdir -p "$OUT"
PIDS=()
PASS=0
FAIL=0

cleanup() {
    for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
    sleep 0.3
    for p in "${PIDS[@]}"; do kill -9 "$p" 2>/dev/null; done
}
trap cleanup EXIT
ok() { echo "PASS  $*"; PASS=$((PASS + 1)); }
ko() { echo "FAIL  $*"; FAIL=$((FAIL + 1)); }
check() { local name=$1; shift; if "$@"; then ok "$name"; else ko "$name"; fi; }

for tool in dbus-daemon busctl sway Xvfb python3; do
    command -v "$tool" >/dev/null || { echo "SKIP: $tool is not installed"; exit 0; }
done
[ -x "$BIN" ] && [ -x "$FAKE" ] || { echo "build first: cargo build -p sonolux --bin sonolux --example fake_systemd"; exit 2; }

export XDG_RUNTIME_DIR="$OUT/run"
mkdir -p "$XDG_RUNTIME_DIR" "$OUT/home" && chmod 700 "$XDG_RUNTIME_DIR"
export SONOLUX_CONFIG="$OUT/config.toml" HOME="$OUT/home" XDG_CONFIG_HOME="$OUT/home/.config" XDG_STATE_HOME="$OUT/home/.local/state"
export XDG_CACHE_HOME="$OUT/cache" SONOLUX_GPU=software
unset DISPLAY WAYLAND_DISPLAY SWAYSOCK SONOLUX_SOCKET NOTIFY_SOCKET XDG_CURRENT_DESKTOP XDG_SESSION_TYPE
cat >"$SONOLUX_CONFIG" <<EOF
[audio]
backend = "synthetic"

[[instance]]
name = "desktop"
mode = "desktop"
anchor = "bottom"
height = "30%"
preset = "bars"
EOF

# The session bus, and the "systemd user manager" on it, knowing no display.
dbus-daemon --session --nofork --address="unix:path=$XDG_RUNTIME_DIR/bus" >"$OUT/dbus.log" 2>&1 &
PIDS+=($!)
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
for _ in $(seq 1 50); do [ -S "$XDG_RUNTIME_DIR/bus" ] && break; sleep 0.1; done
start_manager() {
    "$FAKE" "PATH=$PATH" "HOME=$HOME" "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" >"$OUT/manager-$1.log" 2>&1 &
    M=$!
    PIDS+=($M)
    for _ in $(seq 1 50); do grep -q READY "$OUT/manager-$1.log" 2>/dev/null && return 0; sleep 0.1; done
    return 1
}
mgr() { busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager "$@" >/dev/null; }

# The unit's notification socket: what `systemctl status` would show.
listen_notify() {
    python3 - "$1" "$2" >/dev/null 2>&1 <<'PY' &
import os, socket, sys
path, log = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(path)
with open(log, "a", buffering=1) as f:
    while True:
        f.write(s.recv(4096).decode(errors="replace") + "\n")
PY
    PIDS+=($!)
    sleep 0.3
}

answering() { "$BIN" status >/dev/null 2>&1; }
wait_answering() { for _ in $(seq 1 ${1:-80}); do answering && return 0; sleep 0.1; done; return 1; }
surface_ready() { grep -qE "surface#1: (ready|desktop window)" "$1"; }

# run_case NAME DISPLAY-VAR DISPLAY-VALUE: the whole login replay.
run_case() {
    local name=$1 var=$2 value=$3
    start_manager "$name" || { ko "$name: the stand-in manager starts"; return; }
    listen_notify "$OUT/notify-$name.sock" "$OUT/notify-$name.log"
    NOTIFY_SOCKET="$OUT/notify-$name.sock" "$BIN" daemon --wait-for-display >"$OUT/daemon-$name.log" 2>&1 &
    local D=$!
    PIDS+=($D)
    sleep 2
    check "$name: with no display yet the daemon waits (alive)" kill -0 $D
    check "$name: ... and does not answer yet" bash -c "! \"$BIN\" status >/dev/null 2>&1"
    check "$name: ... and its unit status says why" grep -q "^STATUS=Waiting for the desktop session" "$OUT/notify-$name.log"
    check "$name: ... and its log too" grep -q "waiting until the desktop session tells systemd" "$OUT/daemon-$name.log"
    # Unrelated jobs finish; still no display.
    mgr StartUnit ss dbus.socket replace
    mgr StartUnit ss some-other.service replace
    sleep 1
    check "$name: unrelated jobs: still waiting" bash -c "kill -0 $D && ! \"$BIN\" status >/dev/null 2>&1"
    # The desktop publishes its display: systemd sends no signal for that...
    mgr SetEnvironment as 3 "$var=$value" "XDG_CURRENT_DESKTOP=test" "XDG_SESSION_TYPE=$name"
    sleep 1
    check "$name: display published, no job yet: still waiting (systemd says nothing)" bash -c "! \"$BIN\" status >/dev/null 2>&1"
    # ... then starts its session units.
    mgr StartUnit ss test-session.target replace
    check "$name: after the session's next job the daemon answers" wait_answering 100
    check "$name: in the same process (systemd watches the pid)" bash -c "[ \"\$(\"$BIN\" status --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[\"pid\"])')\" = $D ]"
    sleep 2
    check "$name: it drew on the published display" surface_ready "$OUT/daemon-$name.log"
    check "$name: the unit status is cleared" bash -c "tail -n 1 \"$OUT/notify-$name.log\" | grep -qx 'STATUS='"
    check "$name: it took the session's variables" bash -c "tr '\\0' '\\n' </proc/$D/environ | grep -qx 'XDG_SESSION_TYPE=$name'"
    "$BIN" quit >/dev/null 2>&1
    for _ in $(seq 1 50); do kill -0 $D 2>/dev/null || break; sleep 0.1; done
    kill $M 2>/dev/null
    sleep 0.5
}

# ------------------------------------------------------------------ Wayland
echo "output HEADLESS-1 resolution 1280x720" >"$OUT/sway.conf"
WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman sway -c "$OUT/sway.conf" >"$OUT/sway.log" 2>&1 &
SWAY=$!
PIDS+=($SWAY)
for _ in $(seq 1 50); do ls "$XDG_RUNTIME_DIR"/wayland-? >/dev/null 2>&1 && break; sleep 0.1; done
WL=$(basename "$(ls "$XDG_RUNTIME_DIR"/wayland-? | head -1)")
run_case wayland WAYLAND_DISPLAY "$WL"

# ---------------------------------------------------------------------- X11
Xvfb :97 -screen 0 1280x720x24 >"$OUT/xvfb.log" 2>&1 &
PIDS+=($!)
sleep 1
run_case x11 DISPLAY ":97"

# ------------------------------------------------- no waiting needed or possible
# A display already known: it starts at once and needs no D-Bus at all.
DBUS_SESSION_BUS_ADDRESS="unix:path=$OUT/no-such-bus" WAYLAND_DISPLAY=$WL \
    "$BIN" daemon --wait-for-display >"$OUT/daemon-known.log" 2>&1 &
D=$!
PIDS+=($D)
check "display known at start: answers without asking systemd" wait_answering 80
"$BIN" quit >/dev/null 2>&1
sleep 1
# No user manager to ask: fail (systemd restarts it within its start limit).
DBUS_SESSION_BUS_ADDRESS="unix:path=$OUT/no-such-bus" timeout 10 "$BIN" daemon --wait-for-display >"$OUT/daemon-nobus.log" 2>&1
code=$?
check "no user manager to ask: exits with an error ($code)" bash -c "[ $code -ne 0 ] && [ $code -ne 124 ]"
check "... saying why" grep -q "systemd" "$OUT/daemon-nobus.log"
# The manager goes away while it waits: exit with an error, not hang.
start_manager lost || ko "lost: the stand-in manager starts"
"$BIN" daemon --wait-for-display >"$OUT/daemon-lost.log" 2>&1 &
D=$!
PIDS+=($D)
sleep 1.5
kill $M
for _ in $(seq 1 50); do kill -0 $D 2>/dev/null || break; sleep 0.1; done
if kill -0 $D 2>/dev/null; then
    ko "the manager goes away while waiting: the daemon exits"
    kill $D
else
    ok "the manager goes away while waiting: the daemon exits"
    wait $D 2>/dev/null
    code=$?
    check "... with an error status ($code)" bash -c "[ $code -ne 0 ]"
    check "... saying why" grep -q "went away" "$OUT/daemon-lost.log"
fi
# Not with --headless or --detach (nothing to wait for / ambiguous).
check "--wait-for-display refuses --headless" bash -c "! \"$BIN\" daemon --wait-for-display --headless >/dev/null 2>&1"

echo "== login wait: $PASS passed, $FAIL failed ($OUT)"
[ "$FAIL" -eq 0 ]
