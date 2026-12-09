#!/bin/bash
# The layer rules on the rig: which namespaces get the blur behind them,
# and from what opacity of the layer's own, and that a layer's own
# ext-background-effect region takes the place of that opacity. A black sheet of one alpha
# lies over a terminal full of text; how sharp the text still is under it
# says whether the backdrop was blurred.
set -u
. "$(dirname "$0")/lib.sh"
run=$SHOJI_RUN_DIR
box="372 294 280 180"
foot -a text sh -c 'for n in $(seq 400); do printf "%s" "the quick brown fox jumps over 0123456789 "; done; sleep 600' >/dev/null 2>&1 & sleep 1.5
key Super+f 1
grim "$run/80-text.png"; base=$(px edge "$run/80-text.png" $box)
echo "the text alone: sharpness $base"
sheet() {
  local namespace=$1 alpha=$2 name=$3
  layer "$namespace" overlay none 300 200 --color "${alpha}000000"; local pid=$!
  sleep 1; grim "$run/$name.png"; kill "$pid"; sleep 0.5
  local edge; edge=$(px edge "$run/$name.png" $box)
  python3 - "$base" "$edge" "$alpha" "$namespace" <<'PY'
import sys
base, edge, alpha, namespace = float(sys.argv[1]), float(sys.argv[2]), int(sys.argv[3], 16) / 255, sys.argv[4]
plain = base * (1 - alpha)
print(f"{namespace} at alpha {alpha:.2f}: sharpness {edge}, {plain:.2f} if nothing were blurred -> {'blurred' if edge < plain * 0.5 else 'not blurred'}")
PY
}
step "0.2 for the bar's kind: a clear gap is left alone, anything denser is frosted"
sheet formalshell:bar 1a 81-bar-010
sheet formalshell:bar 66 82-bar-040
sheet formalshell:osd 66 83-osd-040
step "0.6 for the modal kind: a scrim is left alone, a card is frosted"
sheet formalshell:menu 66 84-menu-040
sheet formalshell:menu b3 85-menu-070
sheet formalshell:notifications 66 86-notifications-040
sheet formalshell:notifications b3 87-notifications-070
step "the veil and what the settings do not name get no blur"
sheet formalshell:veil b3 88-veil-070
sheet other b3 89-other-070
# A 300x200 sheet with a blur region of its own, read in three 80px wide
# boxes: the left and right third inside the region's two rects, the
# middle one in the gap between them.
thirds=("372 294 80 180" "472 294 80 180" "572 294 80 180")
for b in "${thirds[@]}"; do bases+=("$(px edge "$run/80-text.png" $b)"); done
region() {
  local namespace=$1 alpha=$2 blur=$3 name=$4 got=() i
  layer "$namespace" overlay none 300 200 --color "${alpha}000000" --blur "$blur"; local pid=$!
  sleep 1; grim "$run/$name.png"; kill "$pid"; sleep 0.5
  for i in 0 1 2; do got+=("$(px edge "$run/$name.png" ${thirds[i]})"); done
  python3 - "$namespace" "$alpha" "$blur" "${bases[@]}" "${got[@]}" <<'PY2'
import sys
namespace, alpha, blur = sys.argv[1], int(sys.argv[2], 16) / 255, sys.argv[3]
base, got = [float(v) for v in sys.argv[4:7]], [float(v) for v in sys.argv[7:10]]
said = ["blurred" if g < b * (1 - alpha) * 0.5 else "sharp" for b, g in zip(base, got)]
print(f"{namespace} at alpha {alpha:.2f}, region {blur}: left {said[0]} ({got[0]}), gap {said[1]} ({got[1]}), right {said[2]} ({got[2]})")
PY2
}
step "a region of the layer's own: its rects are frosted and nothing else, whatever the alpha"
region formalshell:menu b3 "0,0,100,200;200,0,100,200" 91-menu-region-070
region formalshell:bar 1a "0,0,100,200;200,0,100,200" 92-bar-region-010
region formalshell:menu b3 none 93-menu-region-none
region other b3 "0,0,100,200;200,0,100,200" 94-other-region-070
step "theme.set with blur off: nothing is frosted"
ipc theme.set '{"colors":{},"chrome":{"blur":false}}' >/dev/null; sleep 0.8; ipc state.get | jq -c '.chrome.blur'
sheet formalshell:menu b3 90-menu-070-no-blur
step "the log"
grep -E " (WARN|ERROR) |panicked" "$SHOJI_RUN_LOG" | grep -v "cliphist\|fcitx\|cursor image\|cursor theme\|smithay::backend\|backend::tty\|XWayland\|xwayland" | cut -c1-300 | tail -12
