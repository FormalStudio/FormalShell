#!/bin/bash
# A rounded opaque window over one that redraws every frame. The damage
# tracker keeps the window under's damage whole and leaves out of its draw
# what an opaque region above covers. The GPU time the core spends (its
# DRM fdinfo) is printed with the top opaque, at 0.99 with no blur and
# gone; nested, labwc's own blit drowns the difference. Then the parent's
# own picture of the winit window after each move and resize, and with a
# 0.99 window in its place, has to match the same scene redrawn whole once
# the workspace comes back.
set -u
. "$(dirname "$0")/lib.sh"
run=$SHOJI_RUN_DIR
parent() { WAYLAND_DISPLAY=/run/user/$(id -u)/wayland-0 grim "$run/$1.png"; }
rect() { ipc state.get | jq -r --arg app "$1" '.windows[] | select(.appId == $app) | .rect | "\(.x) \(.y) \(.width) \(.height)"'; }
gpu_ns() {
  local pid; pid=$(pgrep -u "$(id -u)" -x formalwm | head -1)
  for f in /proc/"$pid"/fdinfo/*; do grep -s '^drm-client-id\|^drm-engine-render' "$f" | tr '\n' ' '; echo; done \
    | awk '/drm-client-id/ { for (i = 1; i <= NF; i++) { if ($i == "drm-client-id:") c = $(i + 1); if ($i == "drm-engine-render:") n[c] = $(i + 1) } } END { s = 0; for (c in n) s += n[c]; print s }'
}
busy() { local a b; a=$(gpu_ns); sleep 4; b=$(gpu_ns); echo "$1: $(( (b - a) / 4000000 )) ms of GPU a second"; }
compare() {
  echo "$1 against the whole redraw: $(magick compare -metric RMSE "$run/$1.png" "$run/$1-whole.png" null: 2>&1)"
}
whole() {
  ipc workspace.focus '{"id":"2"}' >/dev/null; sleep 0.6
  ipc workspace.focus '{"id":"1"}' >/dev/null; sleep 1
  parent "$1-whole"
}
place() { ipc window.place "{\"id\":\"$(id_of "$1")\",\"x\":$2,\"y\":$3,\"width\":$4,\"height\":$5}" >/dev/null; sleep 1; }

sed -i 's|"rules": \[|"rules": [ {"match": {"appId": "top"}, "float": true}, {"match": {"appId": "glass"}, "float": true, "opacity": 0.99, "noBlur": true},|' "$XDG_CONFIG_HOME/formalwm/settings.json"
sleep 1.5
foot -a under sh -c 'while :; do head -c 3000 /dev/urandom | base64; sleep 0.02; done' >/dev/null 2>&1 & under=$!
sleep 1.5
foot -a top >/dev/null 2>&1 &
sleep 1.5
ipc window.float "{\"id\":\"$(id_of top)\",\"floating\":true}" >/dev/null; sleep 0.6
ipc window.place "{\"id\":\"$(id_of top)\",\"x\":262,\"y\":184,\"width\":500,\"height\":400}" >/dev/null; sleep 1
echo "top at $(rect top), under at $(rect under)"

read -r ux uy uw uh <<< "$(rect under)"
place top $((ux + 16)) $((uy + 16)) $((uw - 32)) $((uh - 32))
step "the window under redraws every frame; GPU time with the top opaque, then at 0.99 with no blur"
busy "opaque top over $(rect under)"; shot 80-cull
foot -a glass >/dev/null 2>&1 & sleep 1.5
ipc window.float "{\"id\":\"$(id_of glass)\",\"floating\":true}" >/dev/null; sleep 0.6
ipc window.close "{\"id\":\"$(id_of top)\"}" >/dev/null; sleep 0.8
place glass $((ux + 16)) $((uy + 16)) $((uw - 32)) $((uh - 32))
busy "0.99 top at $(rect glass)"
ipc window.close "{\"id\":\"$(id_of glass)\"}" >/dev/null; sleep 0.8
busy "no top"
foot -a top >/dev/null 2>&1 & sleep 1.5
ipc window.float "{\"id\":\"$(id_of top)\",\"floating\":true}" >/dev/null; sleep 0.6

step "the window under held still, the top moved and resized, then a 0.99 one: the parent's picture against a whole redraw"
kill "$under"; foot -a under2 sh -c 'seq 1 2000 | tr "\n" " "; sleep 600' >/dev/null 2>&1 &
sleep 1.5
ipc window.focus "{\"id\":\"$(id_of top)\"}" >/dev/null; sleep 0.5
ipc window.place "{\"id\":\"$(id_of top)\",\"x\":262,\"y\":184,\"width\":500,\"height\":400}" >/dev/null; sleep 1
for at in "140 120 420 300" "300 200 520 380" "180 150 300 250"; do
  read -r x y w h <<< "$at"
  place top "$x" "$y" "$w" "$h"
  parent "81-place-$x"; whole "81-place-$x"; compare "81-place-$x"
done
ipc window.close "{\"id\":\"$(id_of top)\"}" >/dev/null; sleep 0.8
foot -a glass >/dev/null 2>&1 & sleep 1.5
ipc window.float "{\"id\":\"$(id_of glass)\",\"floating\":true}" >/dev/null; sleep 0.6
place glass 200 160 420 300
parent 82-glass; whole 82-glass; compare 82-glass
