#!/bin/bash
# hostscanout.sh's half on g815, run as a rig slot user in a logind session
# on a VT of its own while nobody is logged in on seat0: the installed
# formalwm on g815's own screens (--tty), on a copy of the owner's settings
# with direct scanout on, the installed shell on a bus of its own, and
# testgame.py fullscreen as a Wayland game (Vulkan and GL) and an X11 one,
# then the same Vulkan game with scanout off. Output in ~/scanout-runs/<time>.
set -u
out=$HOME/scanout-runs/$(date +%H%M%S)
rt=/run/user/$(id -u)/scanout
mkdir -p "$out/log" "$out/config/formalwm" "$out/config/formalshell" "$out/state" "$out/cache"
mkdir -p -m 700 "$rt"
wm_bin=/opt/fspec/current/bin/formalwm
fs_bin=/opt/fspec/current/bin/formalshell
src=$HOME/gametest-runs
game="python3 $src/testgame.py"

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
transitions() { since | grep -E "direct scanout (engaged|disengaged)" | grep -o 'output=[^ ]*.*' | cut -c1-200; }
frame() {
  since | grep "fullscreen frame result" | tail -1 \
    | grep -oE '(should_tear|primary_scanout|zero_copy_count|rendered_count|format_unsupported_count|scanout_failed_count)=[^ ]*' | tr '\n' ' '
  echo
}
fps() { grep -o '"fps": [0-9.]*' "$1" | awk '{print $2}' | sort -n | awk '{a[NR]=$1} END {if (NR) printf "median %s fps over %d s\n", a[int((NR+1)/2)], NR; else print "no fps"}'; }
play() {
  local name=$1 env=$2 args=$3
  mark "$name"
  spawn "$env $game $args --seconds 10 > $out/$name.out 2>&1"
  sleep 6
  grim "$out/$name.png" 2>/dev/null
  echo "toast: a critical notification over the game"
  notify-send -u critical -a scanouttest "over the game" "a toast" 2>/dev/null
  sleep 2
  # A critical toast never times out: dismissed, the game goes back on the plane.
  "$fs_bin" ipc call notifications dismissAll >/dev/null 2>&1
  sleep 3
  grep -m1 -o '"driver": "[a-z0-9]*"' "$out/$name.out"
  echo "transitions:"; transitions
  echo "last frame: $(frame)"
  echo "fps: $(fps "$out/$name.out")"
}
sleep 5

mark "outputs"
ipc outputs.get | jq -c '.[] | {name, width, height, refresh, scale, vrr}'

play vulkan-wayland "SDL_RENDER_DRIVER=vulkan" "--driver wayland --desktop --class steam_app_481 --novsync"
play gl-wayland "SDL_RENDER_DRIVER=opengl" "--driver wayland --desktop --class steam_app_482 --novsync"
play vulkan-x11 "SDL_RENDER_DRIVER=vulkan" "--driver x11 --desktop --class steam_app_483 --novsync"

mark "scanout off"
strip < "$src/owner-host.json" | jq '.directScanout = false' > "$out/config/formalwm/host.json"
printf 'reload\n' | socat - UNIX-CONNECT:"$rt/shojiwm.$display.sock" >/dev/null
sleep 1
play vulkan-wayland-off "SDL_RENDER_DRIVER=vulkan" "--driver wayland --desktop --class steam_app_481 --novsync"

mark "the log"
clean | grep -E " (WARN|ERROR) |panicked" | grep -v "cliphist\|fcitx\|cursor image\|cursor theme" | cut -c1-240 | sort | uniq -c | sort -rn | head -12
echo "run in $out"
