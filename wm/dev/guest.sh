#!/bin/bash
# The slot's half of dev/check.sh: a session of the formalwm at FWM_BIN
# nested in the slot's headless labwc at 1024x768 (FWM_SCALE, default 1)
# on the owner's settings from wm/example, with foot for the terminal,
# running the script named in $1, its screenshots and log copied to
# FWM_OUT. FWM_SHELL names a shell for the session's start script to run.
set -euo pipefail
wm=$(cd "$(dirname "$0")/.." && pwd)
config=$HOME/fwm-config
rm -rf "$config" && mkdir -p "$config/formalwm"
cp "$wm/example/settings.json" "$config/formalwm/"
# FWM_HOST names another host file under dev/.
if [ -n "${FWM_HOST:-}" ]; then
  cp "$wm/dev/$FWM_HOST" "$config/formalwm/host.json"
else
  echo '{"terminal": "foot", "outputs": [{"scale": '"${FWM_SCALE:-1}"'}]}' > "$config/formalwm/host.json"
fi
cat > "$config/formalwm/formalshell-start.sh" <<'START'
test -S "$XDG_RUNTIME_DIR/shojiwm-$WAYLAND_DISPLAY.sock" && up=up || up=missing
echo "display $WAYLAND_DISPLAY, socket $up" > "$XDG_CONFIG_HOME/started"
# A locked start, as the locked login has it: the marker the shell takes
# the lock on, a window started with the session, and a screenshot as often
# as grim can take one from here on.
if [ "${FORMALWM_START_LOCKED:-}" = 1 ]; then
  mkdir -p "$XDG_CONFIG_HOME/burst" "$XDG_RUNTIME_DIR/formalshell"
  : > "$XDG_RUNTIME_DIR/formalshell/login-lock"
  ( for i in $(seq -w 70); do grim "$XDG_CONFIG_HOME/burst/$i-$(date +%s%3N).png"; done ) > /dev/null 2>&1 &
  "$(dirname "$SHOJI_BIN")/fwm-drag" autostart > /dev/null 2>&1 &
fi
[ -z "${FWM_SHELL:-}" ] || exec "$FWM_SHELL" > "$XDG_CONFIG_HOME/shell.log" 2>&1
START
export FWM_SHELL=${FWM_SHELL:-} FWM_KEYS=${FWM_KEYS:-} FORMALWM_FRAMES="$config/frames" FORMALWM_CURSOR="$config/cursor"
[ -z "${FWM_LOCKED:-}" ] || export FORMALWM_START_LOCKED=1
# FWM_TIMING has the core log every frame's render and cpu time and the
# rate it presents at.
if [ -n "${FWM_TIMING:-}" ]; then
  export SHOJI_ANIMATION_TIMING_DEBUG=1 SHOJI_ANIMATION_SPIKE_THRESHOLD_MS=0.001 SHOJI_PRESENT_RATE_DEBUG=1
  export SHOJI_LOG_RATE_LIMIT=0
fi
# The nested backend takes no keys over the control socket.
export FWM_KEYS=${FWM_KEYS:-wtype}
export XDG_CONFIG_HOME="$config" SHOJI_BIN="$FWM_BIN" SHOJI_RUN_TIMEOUT=${FWM_TIMEOUT:-240} SHOJI_WINIT_SIZE=1024x768
export FWM_SCRIPT="$wm/dev/${1:-session.sh}"
status=0
bash "$(dirname "$wm")/dev/compositor/shoji-run.sh" -- bash -c 'echo "$SHOJI_RUN_DIR" > ~/fwm-last-run; exec bash "$FWM_SCRIPT"' || status=$?
run=$(cat ~/fwm-last-run)
mkdir -p "$FWM_OUT"
cp -r "$run"/*.png "$run/log" "$FWM_OUT/" 2>/dev/null || true
chmod -R a+rX "$FWM_OUT"
exit "$status"
