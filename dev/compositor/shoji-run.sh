#!/usr/bin/env bash
# shoji-run.sh -- <command...>: formalwm nested in the slot's headless
# labwc ($WAYLAND_DISPLAY, the rig parent) as a window of SHOJI_WINIT_SIZE,
# <command> run inside its session, everything torn down after; exits with
# the command's status, 125 when the session never came up.
#
#   SHOJI_BIN          the compositor binary
#   SHOJI_RUN_TIMEOUT  seconds the command may run (default 900)
#   SHOJI_WINIT_SIZE   the window, so the output's mode (default 1920x1080);
#                      the parent's output is given that mode for the run
#                      (parent-mode.py) and its own back after, since labwc
#                      fits a window into its output
#
# Inside the command: WAYLAND_DISPLAY and XDG_RUNTIME_DIR (private to the
# run), SHOJIWM_SOCKET (the control socket: "quit", "reload" or
# "key <chord>"), SHOJI_IPC_SOCKET, SHOJI_RUN_DIR and SHOJI_RUN_LOG.
set -euo pipefail
[ "${1:-}" = -- ] && shift
[ $# -gt 0 ] || { echo "usage: shoji-run.sh -- <command...>" >&2; exit 2; }
bin=${SHOJI_BIN:?SHOJI_BIN names the compositor}
[ -x "$bin" ] || { echo "shoji-run: no executable compositor at $bin" >&2; exit 125; }
[ -n "${WAYLAND_DISPLAY:-}" ] || { echo "shoji-run: no parent compositor (WAYLAND_DISPLAY) to nest in" >&2; exit 125; }

host_runtime_dir=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
case $WAYLAND_DISPLAY in
  /*) parent=$WAYLAND_DISPLAY ;;
  *) parent=$host_runtime_dir/$WAYLAND_DISPLAY ;;
esac
runs=$HOME/shoji-runs
run_dir=$runs/$(date +%Y%m%d-%H%M%S)-$$
mkdir -p "$run_dir/log"
# Kept short: a socket path has to fit in 108 bytes.
rt=$host_runtime_dir/shoji-run-$$
mkdir -m 700 "$rt"

size=${SHOJI_WINIT_SIZE:-1920x1080}
here=$(cd "$(dirname "$0")" && pwd)
parent_size=$(WAYLAND_DISPLAY=$parent python3 "$here/parent-mode.py" get)
comp_pid=""
cleanup() {
  local status=$?
  if [ -n "$comp_pid" ] && kill -0 "$comp_pid" 2>/dev/null; then
    kill "$comp_pid" 2>/dev/null || true
    for _ in $(seq 50); do kill -0 "$comp_pid" 2>/dev/null || break; sleep 0.1; done
    kill -KILL "$comp_pid" 2>/dev/null || true
  fi
  case $parent_size in
    *x*) WAYLAND_DISPLAY=$parent python3 "$here/parent-mode.py" "$parent_size" || true ;;
  esac
  rm -rf "$rt"
  ls -1dt "$runs"/*/ 2>/dev/null | tail -n +31 | xargs -r rm -rf
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

WAYLAND_DISPLAY=$parent python3 "$here/parent-mode.py" "$size" \
  || { echo "shoji-run: the parent's output cannot take $size" >&2; exit 125; }
unset DISPLAY WAYLAND_SOCKET HYPRLAND_INSTANCE_SIGNATURE SHOJIWM_SOCKET
env XDG_RUNTIME_DIR="$rt" WAYLAND_DISPLAY="$parent" SHOJI_WINIT_SIZE="$size" \
  SHOJI_LOG_DIR="$run_dir/log" SHOJI_LOG_ROTATE=off \
  "$bin" > "$run_dir/stdout.log" 2>&1 &
comp_pid=$!
echo "$bin" > "$run_dir/command"

display=""
for _ in $(seq 300); do
  if ! kill -0 "$comp_pid" 2>/dev/null; then
    echo "shoji-run: the compositor exited during startup; $run_dir:" >&2
    tail -n 20 "$run_dir/stdout.log" "$run_dir/log/latest.log" >&2 2>/dev/null || true
    exit 125
  fi
  for sock in "$rt"/wayland-[0-9]*; do
    case $sock in *.lock) continue ;; esac
    if [ -S "$sock" ] && [ -S "$rt/shojiwm-${sock##*/}.sock" ]; then
      display=${sock##*/}
      break 2
    fi
  done
  sleep 0.1
done
[ -n "$display" ] || { echo "shoji-run: no Wayland socket within 30 s; see $run_dir" >&2; exit 125; }

export XDG_RUNTIME_DIR=$rt
export WAYLAND_DISPLAY=$display
export SHOJIWM_SOCKET=$rt/shojiwm.$display.sock
export SHOJI_IPC_SOCKET=$rt/shojiwm-$display.sock
export SHOJI_RUN_DIR=$run_dir
export SHOJI_RUN_LOG=$run_dir/log/latest.log
echo "shoji-run: $display nested in $parent, run directory $run_dir" >&2

status=0
timeout -k 5 "${SHOJI_RUN_TIMEOUT:-900}" "$@" || status=$?
[ "$status" = 124 ] && echo "shoji-run: the command hit SHOJI_RUN_TIMEOUT" >&2
kill -0 "$comp_pid" 2>/dev/null || echo "shoji-run: the compositor died while the command ran; see $run_dir" >&2
exit "$status"
