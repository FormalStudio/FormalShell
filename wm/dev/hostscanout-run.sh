#!/bin/bash
# hostscanout.sh's half on g815, run as a rig slot user in a logind session
# on a VT of its own: formalwm on g815's own screens (--tty), on a copy of the
# owner's settings with direct scanout on, the shell on a bus of its own, and
# games on them. Each step reads the core's own verdict off `outputs.get`
# (`scanout`, `tearing`, `vrrState`) and prints PASS or FAIL with the outputs'
# states. frameprobe (FWM_PROBE) is a Wayland client that counts frame
# callbacks and presentation feedback and can tag its surface HDR; the steps
# that need it are skipped without it. Output in ~/scanout-runs/<time>.
set -u
out=$HOME/scanout-runs/$(date +%H%M%S)
rt=/run/user/$(id -u)/scanout
mkdir -p "$out/log" "$out/config/formalwm" "$out/config/formalshell" "$out/state" "$out/cache"
mkdir -p -m 700 "$rt"
exec > >(tee "$out/run.txt") 2>&1
src=$HOME/gametest-runs
wm_bin=${FWM_BIN:-/opt/fspec/current/bin/formalwm}
fs_bin=${FS_BIN:-/opt/fspec/current/bin/formalshell}
probe=$src/frameprobe
game="python3 $src/testgame.py"
fails=0

strip() { python3 -c '
import re, sys
text = sys.stdin.read()
text = re.sub(r"^\s*//.*$", "", text, flags=re.M)
text = re.sub(r",(\s*[}\]])", r"\1", text)
print(text)'; }
strip < "$src/owner-settings.json" | jq '.terminal = "foot"' > "$out/config/formalwm/settings.json"
strip < "$src/owner-host.json" | jq '.directScanout = true' > "$out/config/formalwm/host.json"
jq 'del(.airplay, .localsend, .caffeinate, .greeter)' "$src/owner-shell.json" > "$out/config/formalshell/settings.json"
# formalwm reaches logind for the seat over the real system bus; the shell
# gets an empty one, so it never touches the host's NetworkManager or BlueZ.
cat > "$out/config/formalwm/formalshell-start.sh" <<START
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=$rt/no-system-bus
exec "$fs_bin" > "$out/shell.log" 2>&1
START

env -u WAYLAND_DISPLAY -u DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE -u SHOJIWM_SOCKET -u NOTIFY_SOCKET \
  XDG_RUNTIME_DIR="$rt" XDG_CONFIG_HOME="$out/config" XDG_STATE_HOME="$out/state" XDG_CACHE_HOME="$out/cache" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=$rt/bus" \
  SHOJI_LOG_DIR="$out/log" SHOJI_LOG_ROTATE=off SHOJI_LOG_RATE_LIMIT=0 SHOJI_DIRECT_SCANOUT_DEBUG=1 \
  FORMALWM_FRAMES="$out/frames.jsonl" \
  bash -c 'dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile >/dev/null 2>&1 & exec "$@"' -- "$wm_bin" --tty \
  > "$out/stdout.log" 2>&1 &
wm=$!
trap 'kill $wm 2>/dev/null; sleep 2; kill -9 $wm 2>/dev/null; pkill -u "$(id -u)" -f "address=unix:path=$rt/bus"' EXIT

export XDG_RUNTIME_DIR=$rt XDG_CONFIG_HOME=$out/config XDG_STATE_HOME=$out/state XDG_CACHE_HOME=$out/cache
export DBUS_SESSION_BUS_ADDRESS=unix:path=$rt/bus DBUS_SYSTEM_BUS_ADDRESS=unix:path=$rt/no-system-bus
unset DISPLAY HYPRLAND_INSTANCE_SIGNATURE
display=""
for _ in $(seq 150); do
  display=$(ls "$rt" 2>/dev/null | grep -E '^wayland-[0-9]+$' | head -1)
  [ -n "$display" ] && [ -S "$rt/shojiwm-$display.sock" ] && break
  sleep 0.1
done
[ -n "$display" ] || { echo "formalwm did not come up on the tty"; tail -30 "$out/stdout.log"; exit 1; }
export WAYLAND_DISPLAY=$display
sock=$rt/shojiwm-$display.sock
log=$out/log/latest.log
ipc() { python3 "$src/shoji-ipc" "$@" --socket "$sock"; }
spawn() { ipc spawn "$(jq -nc --arg c "$1" '{argv: ["sh", "-c", $c]}')" >/dev/null; }
clean() { sed 's/\x1b\[[0-9;]*m//g' "$log"; }
mark() { echo "== $1"; echo "MARK $1" >> "$out/marks"; wc -l < "$log" > "$out/at"; }
since() { clean | tail -n +"$(( $(cat "$out/at") + 1 ))"; }
states() { ipc outputs.get | jq -c '[.[] | select(.enabled) | {name, refresh, scanout, tearing, vrrState}]'; }
# expect <label> <jq filter over outputs.get> [tries of 100ms]
expect() {
  local label=$1 filter=$2 tries=${3:-50} now
  for _ in $(seq "$tries"); do
    now=$(ipc outputs.get 2>/dev/null)
    if printf '%s' "$now" | jq -e "$filter" >/dev/null 2>&1; then
      echo "PASS $label: $(printf '%s' "$now" | jq -c '[.[] | select(.enabled) | {name, scanout, tearing, vrrState}]')"
      return 0
    fi
    sleep 0.1
  done
  echo "FAIL $label: $(states)"
  fails=$((fails + 1))
  return 1
}
# The output named and what it must read: on DP-1 '.scanout == "primary"'.
on() { printf 'any(.[]; .name == "%s" and (%s))' "$1" "$2"; }
# Every change of the states while $1 seconds pass, one line each.
trace() {
  local until=$(( $(date +%s%N) + $1 * 1000000000 )) last="" now
  while [ "$(date +%s%N)" -lt "$until" ]; do
    now=$(states 2>/dev/null)
    [ "$now" != "$last" ] && { echo "  $(date +%s.%N | cut -c7-14) $now"; last=$now; }
    sleep 0.05
  done
}
# The output a fullscreen window landed on: the one whose scanout has a
# candidate.
candidate_output() {
  local name
  for _ in $(seq 80); do
    name=$(ipc outputs.get | jq -r '[.[] | select(.enabled and .scanout != "noCandidate" and .scanout != "disabled")][0].name // empty')
    [ -n "$name" ] && { echo "$name"; return; }
    sleep 0.1
  done
}
hdr_lines() { since | grep -E "auto HDR: fullscreen HDR content changed|output color mode changed" | grep -o 'output=.*' | cut -c1-160; }
# Walk the pointer to the middle of output $1 with relative virtual-pointer
# moves (the compositor may accelerate them, so it takes a few).
pointer_to() {
  local at dx dy
  wlrctl pointer move 1 1
  for _ in 1 2 3 4 5 6; do
    at=$(ipc cursor.pos 2>/dev/null) || { wlrctl pointer move 1 1; continue; }
    read -r dx dy < <(ipc outputs.get | jq -r --argjson at "$at" --arg n "$1" '
      .[] | select(.name == $n) | "\((.x + .width / .scale / 2 - $at.x) | floor) \((.y + .height / .scale / 2 - $at.y) | floor)"')
    [ "${dx#-}" -lt 8 ] && [ "${dy#-}" -lt 8 ] && return 0
    wlrctl pointer move "$dx" "$dy"
    sleep 0.1
  done
  echo "  the pointer did not reach $1: $(ipc cursor.pos 2>/dev/null)"
}
# The HDR_OUTPUT_METADATA blob on the HDR screen's connector, as the driver
# holds it, in hex.
connector_metadata() {
  local driver
  for driver in i915 nvidia-drm amdgpu; do
    modetest -M "$driver" -c 2>/dev/null
  done | awk -v c="$hdr_screen" '
    /^[0-9]+\t[0-9]+\t(connected|disconnected)/ { on = ($4 == c) }
    on && /HDR_OUTPUT_METADATA/ { grab = 1; next }
    grab && /value:/ { taking = 1; next }
    taking && /^\t+[0-9a-f]+$/ { gsub(/\t/, ""); printf "%s", $0; next }
    taking { print ""; grab = 0; taking = 0 }'
}
have_probe() { [ -x "$probe" ] || { echo "SKIP $1: no frameprobe"; return 1; }; }
sleep 5

mark "outputs"
states | jq -c '.[]'
echo "the shell's debug dump:"
for _ in $(seq 40); do
  dump=$("$fs_bin" ipc call debug dump 2>/dev/null) && printf '%s' "$dump" | jq -e .outputs >/dev/null 2>&1 && break
  sleep 0.5
done
printf '%s' "$dump" | jq -c '.outputs[]?' 2>/dev/null || echo "  no dump: ${dump:0:200}"

mark "game"
spawn "SDL_RENDER_DRIVER=vulkan $game --driver wayland --desktop --class steam_app_481 --novsync --seconds 30 > $out/game.out 2>&1"
echo "the states while it maps, with the open animation:"
trace 4
screen=$(candidate_output)
echo "the game is on ${screen:-no output}"
expect "a fullscreen Vulkan game is on the primary plane" "$(on "$screen" '.scanout == "primary"')"
grim -o "$screen" "$out/game.png" 2>/dev/null
# Screencopy frames back to back through the switch to composition and back,
# for wm/target to read: none may lose the game's corner quads.
mkdir -p "$out/switch"
( for i in $(seq -w 1 60); do grim -s 0.25 -o "$screen" "$out/switch/$i-$(date +%s%N | cut -c7-16).png" 2>/dev/null; done ) &
burst=$!
sleep 0.3
notify-send -u critical -a scanouttest "over the game" "a toast" 2>/dev/null
expect "a toast over it composites" "$(on "$screen" '.scanout == "layerSurface"')"
sleep 0.5
"$fs_bin" ipc call notifications dismissAll >/dev/null 2>&1
expect "the toast gone, it is back on the plane" "$(on "$screen" '.scanout == "primary"')"
wait "$burst"
echo "  screencopy frames through the switch: $(ls "$out/switch" | wc -l)"
if have_probe "a floating window"; then
  # formalwm keeps a fullscreen window above floating ones, so a new
  # floating window stays under the game and the plane is kept.
  spawn "$probe --floating 480x320 --app-id floater --seconds 4 > $out/floater.out 2>&1"
  sleep 2
  expect "a floating window opened beside it stays under it" "$(on "$screen" '.scanout == "primary"')" 30
  echo "  the floater's frames: $(grep '"t"' "$out/floater.out" | tail -1)"
  sleep 3
  # A picture in picture is the one window drawn over a fullscreen one.
  spawn "$probe --floating 480x270 --title 'Picture in picture' --app-id pip --seconds 4 > $out/pip.out 2>&1"
  expect "a picture in picture over it takes it off the plane" "$(on "$screen" '.scanout == "floatingWindow"')" 30
  expect "and it is back once the picture closes" "$(on "$screen" '.scanout == "primary"')" 80
fi
pkill -u "$(id -u)" -f testgame.py
expect "no game, no candidate" "$(on "$screen" '.scanout == "noCandidate" and .tearing == "noCandidate"')"

mark "a tape scroll comes to rest"
# The engine's frames since line $1 of its frame trace: how many, and how
# many of them still moved a scroll window.
frames_since() {
  tail -n +"$(( $1 + 1 ))" "$out/frames.jsonl" | jq -s -r '
    [.[] | [.windows[] | select(.app // "" | startswith("scroll-")) | .x]] as $xs
    | "\(length) frames, the last move at frame \([range(1; ($xs | length))] | map(select($xs[.] != $xs[. - 1])) | last // 0)"'
}
for app in scroll-a scroll-b scroll-c scroll-d scroll-e; do spawn "foot -a $app"; sleep 0.7; done
sleep 2
id_of() { ipc state.get | jq -r --arg a "$1" '.windows[] | select(.appId == $a) | .id'; }
at=$(wc -l < "$out/frames.jsonl"); ipc window.focus "$(jq -nc --arg id "$(id_of scroll-a)" '{id: $id}')" >/dev/null; sleep 1.5
echo "  a scroll to rest, 1.5 s: $(frames_since "$at")"
at=$(wc -l < "$out/frames.jsonl"); sleep 2
echo "  the 2 s after: $(frames_since "$at")"
for app in scroll-a scroll-b scroll-c scroll-d scroll-e; do ipc window.close "$(jq -nc --arg id "$(id_of "$app")" '{id: $id}')" >/dev/null; done

if have_probe "pacing across outputs"; then
  mark "pacing across outputs"
  # The slowest output and one beside it, and a rect across their seam.
  # The slowest output and one beside it: a rect across their seam, and one
  # wholly on the slow one, both below the lower of their tops.
  read -r slow fast seam slow_x y < <(ipc outputs.get | jq -r '
    [.[] | select(.enabled) | . + {w: (.width / .scale), h: (.height / .scale)}] as $o
    | ($o | min_by(.refresh)) as $s
    | [$o[] | select(.name != $s.name and (.x == $s.x + $s.w or .x + .w == $s.x))][0] as $f
    | if $f == null then "\($s.name)" else
        (if $f.x > $s.x then $f.x else $s.x end) as $seam
        | "\($s.name) \($f.name) \($seam) \(if $f.x > $s.x then $seam - 700 else $seam + 200 end) \([$s.y, $f.y] | max + 200)"
      end')
  # The callbacks of the last whole second.
  probe_rate() { grep '"t"' "$1" | tail -2 | head -1 | jq -c '{callbacks, presented, discarded}'; }
  place() { ipc window.place "$(jq -nc --arg id "$(id_of "$1")" --argjson x "$2" --argjson y "$3" '{id: $id, x: $x, y: $y, width: 480, height: 320}')" >/dev/null; }
  if [ -n "${fast:-}" ]; then
    spawn "$probe --floating 480x320 --app-id seam --seconds 5 > $out/seam.out 2>&1"; sleep 1
    place seam "$((seam - 240))" "$y"; sleep 4.5
    echo "  across $slow and $fast: $(probe_rate "$out/seam.out")"
    spawn "$probe --floating 480x320 --app-id slow --seconds 5 > $out/slow.out 2>&1"; sleep 1
    place slow "$slow_x" "$y"; sleep 4.5
    echo "  on $slow alone: $(probe_rate "$out/slow.out")"
  else
    echo "SKIP pacing across outputs: no output beside the slowest"
  fi
fi

if have_probe "tearing"; then
  mark "tearing"
  spawn "$probe --output $screen --app-id steam_app_490 --hide-cursor --seconds 6 > $out/tear-hidden.out 2>&1"
  expect "a fullscreen game with the pointer hidden tears" "$(on "$screen" '.tearing == "active"')"
  pkill -u "$(id -u)" -f "frameprobe --output $screen"
  sleep 1
  spawn "$probe --output $screen --app-id steam_app_490 --seconds 6 > $out/tear-shown.out 2>&1"
  sleep 1
  pointer_to "$screen"
  expect "with the pointer shown it does not" "$(on "$screen" '.tearing == "cursorVisible"')"
  pkill -u "$(id -u)" -f "frameprobe --output $screen"
  sleep 1
fi

if have_probe "vrr"; then
  mark "vrr"
  states | jq -c '.[] | {name, vrrState}'
  vrr_screen=$(ipc outputs.get | jq -r --arg s "$screen" '[.[] | select(.enabled and .name == $s and .vrrState != "notCapable")][0].name // empty')
  if [ -n "$vrr_screen" ]; then
    spawn "$probe --output $vrr_screen --app-id steam_app_491 --hide-cursor --seconds 12 > $out/vrr.out 2>&1"
    expect "a fullscreen game turns VRR on" "$(on "$vrr_screen" '.vrrState == "active"')" 80
    trace 4
    sleep 7
    expect "and off once it is gone" "$(on "$vrr_screen" '.vrrState == "off"')" 80
    echo "presentation feedback through the switch:"; cat "$out/vrr.out"
  else
    echo "SKIP vrr: no output is VRR capable"
  fi
fi

if have_probe "a headless output at 120 Hz"; then
  mark "headless 120"
  made=$(ipc outputs.create '{"width": 1920, "height": 1080, "refresh": 120}' | jq -r '.name')
  sleep 1
  states | jq -c ".[] | select(.name == \"$made\")"
  "$probe" --output "$made" --seconds 6 > "$out/headless.out" 2>&1
  cat "$out/headless.out"
  rate=$(grep '"t"' "$out/headless.out" | tail -4 | jq -s 'map(.callbacks) | add / length')
  echo "frame callbacks a second on $made: $rate"
  if jq -ne "$rate >= 115 and $rate <= 125" >/dev/null; then echo "PASS paced at 120"; else echo "FAIL paced at 120"; fails=$((fails + 1)); fi
  ipc outputs.remove "$(jq -nc --arg n "$made" '{name: $n}')" >/dev/null
fi

if have_probe "auto HDR"; then
  mark "auto HDR"
  hdr_screen=${FWM_HDR_OUTPUT:-HDMI-A-1}
  echo "what an SDR-driven auto output offers:"
  "$probe" --output "$hdr_screen" --info --seconds 1 | grep preferred
  mark "PQ with no levels (a browser's tag)"
  spawn "$probe --output $hdr_screen --pq-bare --hide-cursor --seconds 5 > $out/pq-bare.out 2>&1"
  expect "a bare PQ tag is converted, not passed through" "$(on "$hdr_screen" '.scanout == "colorTransform"')"
  sleep 5
  if [ -z "$(hdr_lines)" ]; then echo "PASS no HDR switch for a bare PQ tag"; else echo "FAIL it switched:"; hdr_lines; fails=$((fails + 1)); fi
  mark "PQ with MaxCLL 1000"
  spawn "$probe --output $hdr_screen --pq 1000 --hide-cursor --info --seconds 6 > $out/pq-1000.out 2>&1"
  sleep 4
  grim -o "$hdr_screen" "$out/pq-1000.png" 2>/dev/null
  sleep 4
  hdr_lines
  grep preferred "$out/pq-1000.out"
  if hdr_lines | grep -q 'hdr_content=true'; then echo "PASS HDR content switches the output"; else echo "FAIL no switch"; fails=$((fails + 1)); fi
  if hdr_lines | grep -q 'hdr_content=false'; then echo "PASS and back once it is gone"; else echo "FAIL it stayed HDR"; fails=$((fails + 1)); fi
  mark "scRGB"
  spawn "$probe --output $hdr_screen --scrgb --hide-cursor --seconds 4 > $out/scrgb.out 2>&1"
  sleep 6
  hdr_lines
  if hdr_lines | grep -q 'hdr_content=true'; then echo "PASS scRGB switches the output"; else echo "FAIL no switch for scRGB"; fails=$((fails + 1)); fi
  # HDR10 here shows SDR in the panel's own gamut (formalwm leaves sdrGamut
  # at native); content past SDR white keeps its own primaries, so a BT.2020
  # PQ buffer at the output's levels needs no conversion. This one is shm, so
  # it is composited all the same, for its format.
  mark "PQ at the output's own levels (MaxCLL 400)"
  spawn "$probe --output $hdr_screen --pq 400 --hide-cursor --seconds 8 > $out/pq-400.out 2>&1"
  sleep 4
  expect "PQ content at the output's levels needs no conversion" "$(on "$hdr_screen" '.scanout == "formatRefused"')" 30
  hdr_lines
  sleep 5
  # mpv's swapchain: dmabufs tagged BT.2020 PQ with the peak it tone maps
  # to as MaxCLL, under the display's, so they are the output's own signal.
  mark "mpv, PQ BT.2020"
  spawn "mpv --no-config --msg-level=all=warn --vo=gpu-next --gpu-api=vulkan --target-colorspace-hint=yes \
    --target-trc=pq --target-prim=bt.2020 --target-peak=400 --hdr-compute-peak=no --fs --fs-screen-name=$hdr_screen \
    --length=12 --no-audio --cursor-autohide=always \
    --vf=format=fmt=p010:gamma=pq:primaries=bt.2020 \
    av://lavfi:testsrc2=size=1920x1080:rate=60 > $out/mpv.out 2>&1"
  trace 5
  expect "mpv's PQ dmabufs go on the primary plane" "$(on "$hdr_screen" '.scanout == "primary"')" 40
  connector_metadata > "$out/hdr-metadata-plane.txt"
  grim -o "$hdr_screen" "$out/mpv-plane.png" 2>/dev/null
  notify-send -u critical -a scanouttest "over the video" "a toast" 2>/dev/null
  expect "a toast over it composites" "$(on "$hdr_screen" '.scanout == "layerSurface"')"
  connector_metadata > "$out/hdr-metadata-composited.txt"
  grim -o "$hdr_screen" "$out/mpv-composited.png" 2>/dev/null
  "$fs_bin" ipc call notifications dismissAll >/dev/null 2>&1
  expect "the toast gone, it is back on the plane" "$(on "$hdr_screen" '.scanout == "primary"')"
  if cmp -s "$out/hdr-metadata-plane.txt" "$out/hdr-metadata-composited.txt" && [ -s "$out/hdr-metadata-plane.txt" ]; then
    echo "PASS the connector's HDR metadata is the same on the plane and composited: $(cat "$out/hdr-metadata-plane.txt")"
  else
    echo "FAIL the HDR metadata differs:"; cat "$out/hdr-metadata-plane.txt" "$out/hdr-metadata-composited.txt"; fails=$((fails + 1))
  fi
  sleep 4
  hdr_lines
  switches=$(hdr_lines | grep -c 'mode=Hdr10')
  if [ "$switches" = 1 ]; then echo "PASS mpv switched the output to HDR10 once"; else echo "FAIL mpv switched it $switches times"; fails=$((fails + 1)); fi
  since | grep -o 'fullscreen fast path rejected.*' | sort -u | cut -c1-400 | head -5
  echo "mpv said:"; head -20 "$out/mpv.out"
fi

mark "scanout off"
strip < "$src/owner-host.json" | jq '.directScanout = false' > "$out/config/formalwm/host.json"
printf 'reload\n' | socat - UNIX-CONNECT:"$rt/shojiwm.$display.sock" >/dev/null
sleep 1
spawn "SDL_RENDER_DRIVER=vulkan $game --driver wayland --desktop --class steam_app_481 --novsync --seconds 6 > $out/game-off.out 2>&1"
expect "with directScanout off the game is composited" "$(on "$screen" '.scanout == "disabled"')" 60
sleep 6

mark "the log"
clean | grep -E " (WARN|ERROR) |panicked" | grep -v "cliphist\|fcitx\|cursor image\|cursor theme" | cut -c1-240 | sort | uniq -c | sort -rn | head -12
echo "failures: $fails"
echo "run in $out"
