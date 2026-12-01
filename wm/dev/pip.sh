#!/bin/bash
# Picture in picture on the rig: its ratio through every way a hand resizes
# it, and the tab of one stashed behind an edge. FWM_HOST=host-125.json and
# host-160.json have it at those scales. With FWM_SHELL naming FormalShell the
# tab is photographed in dark and light on both sides; that run outlasts the
# default FWM_TIMEOUT, so give it 420.
set -u
. "$(dirname "$0")/lib.sh"
run=$SHOJI_RUN_DIR
title="Picture in picture"
read -r W H < <(ipc outputs.get | jq -r '[.. | objects | select(.name == "Virtual-4" and .scale?)][0] | "\(.width / .scale | floor) \(.height / .scale | floor)"')
at() { hand --size "${W}x$H" at "$@"; }
field() { ipc state.get | jq -r --arg t "$title" ".windows[] | select(.title == \$t) | $1"; }
pip() { field '.rect | "[\(.x),\(.y) \(.width)x\(.height)] \(.width / .height * 1000 | round / 1000)"'; }
of() { field ".rect | \"$1\""; }
middle() { of '\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)'; }
y() { of '\(.y + .height / 2 | floor)'; }
flick() { at $(middle) press glide $(($1)) "$(y)" 110 release; sleep 1.6; }
stash_left() { at $(middle) press glide $((W / 4)) "$(y)" 500 wait 300 release; sleep 1.4; at $(middle) press glide 0 "$(y)" 500 wait 300 release; sleep 1.6; }
tab() { at $(($1)) "$(y)" "${@:2}"; }

[ -z "${FWM_SHELL:-}" ] || sleep 8
open one two
win "" --title "$title" --size 480x270 > "$run/player.log"; sleep 1.4
step "a 16:9 player under the 28% rule: $W x $H"; pip; shot 64-pip

step "its left edge, its top edge, its corner and Super with the right button, twenty pulls"
for i in 1 2 3 4 5; do
  by=$((i % 2 ? -23 - i : 17))
  at $(of '\(.x - 5) \(.y + .height / 2 | floor)') press glide $(($(of '\(.x)') + by)) "$(y)" 120 wait 120 release; sleep 0.5; pip
  at $(of '\(.x + .width / 2 | floor) \(.y - 5)') press glide $(middle | cut -d' ' -f1) $(($(of '\(.y)') + by)) 120 wait 120 release; sleep 0.5; pip
  at $(of '\(.x - 4) \(.y - 4)') press glide $(($(of '\(.x)') + by)) $(($(of '\(.y)') + by / 3)) 120 wait 120 release; sleep 0.5; pip
  hold Super 1200
  at $(of '\(.x + 20) \(.y + 20)') press right glide $(($(of '\(.x)') + 20 + by)) $(($(of '\(.y)') + 20)) 120 wait 120 release right; sleep 1.4; pip
done
echo "asked of the client last: $(grep -v child "$run/player.log" | grep configure | tail -1)"

step "flicked right: off screen, its tab at the edge, hovered, clicked back"
flick $W; pip; shot 65-stashed-right
tab $((W - 16)); sleep 0.4; shot 66-tab-hover
tab $((W - 16)) press release; sleep 0.12; shot 67-tab-springing; sleep 1.4; pip; at 300 300; sleep 0.3; shot 68-back

step "its tab pulled inward: in the hand, then in the corner"
flick $W; pip
tab $((W - 16)) press glide $((W - 260)) "$(y)" 400 wait 200; shot 69-pulled; hand release; sleep 1.4; pip

step "pushed slowly against the left edge by its middle: stashed; its tab clicked"
stash_left; pip; at 300 300; sleep 0.3; shot 70-stashed-left
tab 16 press release; sleep 1.4; pip

step "over a fullscreen window the tab shows and takes its click; beside it the window does"
stash_left; hand --size "${W}x$H" at 400 200 press release; sleep 0.4; key Super+Shift+f 1.4; shot 71-fullscreen
tab 16 press release; sleep 1.4; pip; stash_left
focus_app; tab 60 press release; sleep 0.6; focus_app; pip; key Super+Shift+f 1.2

step "a bar along the left edge: the tab stands clear of it"
layer bar top left 60 0 --exclusive 60 --color ff3a3a5a; bar=$!; sleep 1.6; pip; shot 72-left-bar
kill $bar; sleep 1.2

if [ -n "${FWM_SHELL:-}" ]; then
  step "the tab on both sides, dark and light"
  for mode in dark light; do
    "$FWM_SHELL" theme mode "$mode" >/dev/null 2>&1; sleep 3
    at 300 300; sleep 0.4; shot "tab-$mode-left"
    tab 16; sleep 0.5; shot "tab-$mode-left-hover"; tab 16 press release; sleep 1.4
    flick $W; at 300 300; sleep 0.4; shot "tab-$mode-right"
    tab $((W - 16)) press release; sleep 1.4; stash_left
  done
fi

step "mpv: 16:9, resized, then a 4:3 and a portrait video in the same window"
ipc window.close "{\"id\":\"$(field .id)\"}" >/dev/null; sleep 1
mpv --no-config --no-terminal --vo=wlshm --ao=null --title="$title" --loop=inf --input-ipc-server="$run/mpv" av://lavfi:testsrc=size=1280x720:rate=30 & sleep 2.5; pip
pull() { at $(of '\(.x - 5) \(.y + .height / 2 | floor)') press glide $(($(of '\(.x)') + $1)) "$(y)" 200 wait 300 release; sleep 1; pip; }
pull -60; pull 31; shot 75-mpv
for size in 640x480 720x1280; do
  echo "{\"command\": [\"loadfile\", \"av://lavfi:testsrc=size=$size:rate=30\"]}" | python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(sys.stdin.read().encode()); s.recv(4096)' "$run/mpv"
  sleep 2; echo "$size:"; pip; pull -24; pull 17; shot "76-mpv-$size"
done
stash_left; pip; shot 77-mpv-stashed; tab 16 press release; sleep 1.4; pip; stash_left

step "closed while it is stashed, it leaves no tab"
edge() { grim -s 1 -g "4,$top 20x40" "$run/$1.png"; px mean "$run/$1.png" 0 0 20 40; }
at 300 300; sleep 0.4; shot 73-before-close; top=$(($(y) - 20)); echo "its tab: $(edge edge-tab)"
ipc window.close "{\"id\":\"$(field .id)\"}" >/dev/null; sleep 1.2; shot 74-closed
echo "the same place after: $(edge edge-closed)"
