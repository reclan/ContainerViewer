#!/bin/bash
# Opt-in smoke test. Requires xvfb, xauth, nxagent, xinput and xdotool.
# Run after cargo build --locked, or supply the path to another binary.
set -euo pipefail
bin=$(realpath "${1:-target/debug/container-viewer}")
test -x "$bin"
workdir=$(mktemp -d)
trap 'find "$workdir" -depth -delete' EXIT
export HOME="$workdir"
export XDG_RUNTIME_DIR="$HOME" XDG_CACHE_HOME="$HOME/cache" XDG_SESSION_TYPE=x11
export SLINT_BACKEND=winit-software
unset WAYLAND_DISPLAY WAYLAND_SOCKET SLINT_SCALE_FACTOR DBUS_SESSION_BUS_ADDRESS
ln -s /bin/false "$HOME/docker"
export PATH="$HOME:$PATH"

# Only inject events inside our private X servers. Run the parent test first,
# as nxagent can grab keyboard focus from other windows on its parent display.
xvfb-run -a -s '-screen 0 1600x1000x24 -dpi 96 -noreset' bash -seu -- "$bin" <<'TEST'
bin=$1
cleanup() {
    for pid in ${app:-} ${agent:-}; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" || true
    done
}
trap cleanup EXIT

expect_setting() {
    for i in {1..50}; do
        if grep -q "\"$1\": $2" "$settings" 2>/dev/null; then return; fi
        kill -0 "$app"
        sleep 0.1
    done
    echo "Expected $1 = $2 on $DISPLAY" >&2
    cat "$settings" >&2
    exit 1
}

check_input() {
    xinput --version | grep "XI version on server: $1\."
    export XDG_CONFIG_HOME="$HOME/config-$1"
    settings="$XDG_CONFIG_HOME/container-viewer/settings.json"
    "$bin" >"$HOME/app.log" 2>&1 &
    app=$!
    window=$(timeout 12 xdotool search --sync --onlyvisible --name '^ContainerViewer$') ||
        { cat "$HOME/app.log" >&2; exit 1; }
    timeout 5 xdotool windowfocus --sync "$window"
    # The initial 1400x875 window at 96 DPI starts in light mode.
    xdotool mousemove --window "$window" 1235 18 click 1
    expect_setting dark true
    xdotool key ctrl+t
    expect_setting dark false
    xdotool key ctrl+equal
    expect_setting ui_zoom 110
    xdotool mousemove --window "$window" 490 415 keydown ctrl click 4 keyup ctrl
    expect_setting ui_zoom 115
    xdotool key ctrl+0
    expect_setting ui_zoom 100
    xdotool mousemove --window "$window" 1380 18 click 1
    timeout 5 tail --pid="$app" -f /dev/null
    wait "$app"
    unset app
    echo "Input and shutdown passed on $DISPLAY"
}

check_input 2
nx=:$((10000 + $$ % 10000))
xauth add "$nx" . "$(mcookie)"
NX_XAUTHORITY="$XAUTHORITY" nxagent "$nx" -display "$DISPLAY" -nolisten tcp -noreset \
    -nopersistent -geometry 1500x950 -dpi 96 -auth "$XAUTHORITY" >"$HOME/nx.log" 2>&1 &
agent=$!
export DISPLAY="$nx"
for i in {1..50}; do
    if xinput --version >/dev/null 2>&1; then break; fi
    sleep 0.1
done
kill -0 "$agent" || { cat "$HOME/nx.log" >&2; exit 1; }
check_input 1
TEST
