#!/bin/bash
# hostgame.sh's half on g815, run as a rig slot user: the installed formalwm
# nested in the slot's headless labwc on a copy of the owner's settings, the
# installed shell in it on a bus of its own, and testgame.py played as an
# X11 game and a Wayland one. Everything lands in ~/gametest-runs/run.
set -u
host_rt=/run/user/$(id -u)
out=$HOME/gametest-runs/run
rt=$host_rt/gametest
mkdir -p "$out/log" "$out/config/formalwm" "$out/config/formalshell" "$out/state" "$out/cache"
mkdir -p -m 700 "$rt"
wm_bin=/opt/fspec/current/bin/formalwm
fs_bin=/opt/fspec/current/bin/formalshell
game="python3 $HOME/gametest-runs/testgame.py"

strip() { python3 -c '
import re, sys
text = sys.stdin.read()
text = re.sub(r"^\s*//.*$", "", text, flags=re.M)
text = re.sub(r",(\s*[}\]])", r"\1", text)
print(text)'; }
strip < "$HOME/gametest-runs/owner-settings.json" | jq '.terminal = "foot"' > "$out/config/formalwm/settings.json"
strip < "$HOME/gametest-runs/owner-host.json" > "$out/config/formalwm/host.json"
jq 'del(.airplay, .localsend, .caffeinate, .greeter)' "$HOME/gametest-runs/owner-shell.json" > "$out/config/formalshell/settings.json"
cat > "$out/config/formalwm/formalshell-start.sh" <<START
exec "$fs_bin" > "$out/shell.log" 2>&1
START

unit=gametest
XDG_RUNTIME_DIR=$host_rt systemd-run --user --scope --quiet --collect --unit="$unit" -p TimeoutStopSec=5 -p RuntimeMaxSec=240 -- \
  env -u HYPRLAND_INSTANCE_SIGNATURE -u SHOJIWM_SOCKET -u DISPLAY -u NOTIFY_SOCKET \
    XDG_RUNTIME_DIR="$rt" WAYLAND_DISPLAY="$host_rt/$(cat "$host_rt/formalshell-rig-display")" \
    XDG_CONFIG_HOME="$out/config" XDG_STATE_HOME="$out/state" XDG_CACHE_HOME="$out/cache" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=$rt/bus" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$rt/no-system-bus" \
    SHOJI_LOG_DIR="$out/log" SHOJI_LOG_ROTATE=off SHOJI_LOG_RATE_LIMIT=0 \
  bash -c 'dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile >/dev/null 2>&1 & exec "$@"' -- "$wm_bin" \
  > "$out/stdout.log" 2>&1 &
trap 'XDG_RUNTIME_DIR=$host_rt systemctl --user stop gametest.scope >/dev/null 2>&1' EXIT

export XDG_RUNTIME_DIR=$rt XDG_CONFIG_HOME=$out/config XDG_STATE_HOME=$out/state XDG_CACHE_HOME=$out/cache
export DBUS_SESSION_BUS_ADDRESS=unix:path=$rt/bus DBUS_SYSTEM_BUS_ADDRESS=unix:path=$rt/no-system-bus
unset HYPRLAND_INSTANCE_SIGNATURE DISPLAY
display=""
for _ in $(seq 100); do
  display=$(ls "$rt" 2>/dev/null | grep -E '^wayland-[0-9]+$' | head -1)
  [ -n "$display" ] && [ -S "$rt/shojiwm-$display.sock" ] && break
  sleep 0.1
done
[ -n "$display" ] || { echo "the nested compositor did not come up"; tail -20 "$out/stdout.log"; exit 1; }
export WAYLAND_DISPLAY=$display
sock=$rt/shojiwm-$display.sock
log=$out/log/latest.log
ipc() { python3 "$HOME/gametest-runs/shoji-ipc" "$@" --socket "$sock"; }
spawn() { ipc spawn "$(jq -nc --arg c "$1" '{argv: ["sh", "-c", $c]}')" >/dev/null; }
wins() { ipc state.get | jq -c '. as $s | [.windows[] | {app: .appId, title: (.title[0:30]), fs: .fullscreen, fl: .floating, content, focused: (.id == $s.focusedWindowId), rect: (.rect | [.x, .y, .width, .height])}]'; }
pacing() { sed 's/\x1b\[[0-9;]*m//g' "$log" | grep "frame pacing changed" | tail -1 | grep -o 'outputs=.*' || echo "no pacing line"; }
step() { echo "== $1"; }
sleep 6

step "the session: outputs, the shell"
ipc outputs.get | jq -c '.[] | {name, width, height, refresh, scale}'
"$fs_bin" ipc call game status 2>&1 | head -3

# The nested backend takes its host window fullscreen with the first
# fullscreen client, which resizes the output under a game still starting.
spawn "$game --driver wayland --desktop --class warmup --seconds 2 >/dev/null 2>&1"; sleep 4
ipc outputs.get | jq -c '.[] | {name, width, height, refresh, scale}'

step "an X11 game, class steam_app_480, exclusive fullscreen at 640x480"
spawn "$game --driver x11 --mode 640x480 --class steam_app_480 --seconds 40 > $out/x11game.out 2>&1"
sleep 6
grep -v '"window"' "$out/x11game.out" | head -5 | cut -c1-400
wins; echo "pacing: $(pacing)"
grim "$out/01-x11-game.png"
"$fs_bin" ipc call game status 2>&1 | head -3

step "the pointer sent to the output's far corner, as the game reads it"
wlrctl pointer move 9000 9000 2>&1 | head -2; sleep 1.5
grep fps "$out/x11game.out" | tail -1
wlrctl pointer move -9000 -9000 2>&1 | head -2; sleep 1.5
grep fps "$out/x11game.out" | tail -1
ipc cursor.pos

step "a normal notification under the game, then a critical one"
notify-send -a gametest "quiet one" "should not toast" 2>&1 | head -1; sleep 1
notify-send -u critical -a gametest "critical one" "should toast" 2>&1 | head -1; sleep 1.5
"$fs_bin" ipc call notifications status 2>&1 | head -5 | cut -c1-300
"$fs_bin" ipc call caffeinate status 2>&1 | head -3 | cut -c1-300
grim "$out/02-notifications.png"

step "Steam's toast as a real X11 window over the game"
spawn "$game --driver x11 --toast --class steam --title notificationtoasts_1_desktop --seconds 8 > $out/toast.out 2>&1"
sleep 3
wins; grim "$out/03-toast.png"
sleep 7; echo "after the toast left:"; wins
grep fps "$out/x11game.out" | tail -3

step "a Wayland game, app id steam_app_481, fullscreen at the desktop's mode"
pkill -f "class steam_app_480"; sleep 1.5
spawn "$game --driver wayland --desktop --class steam_app_481 --seconds 12 > $out/wlgame.out 2>&1"
sleep 5
head -3 "$out/wlgame.out" | cut -c1-300
wins; echo "pacing: $(pacing)"
grim "$out/04-wayland-game.png"
grep fps "$out/wlgame.out" | tail -2
pkill -f "class steam_app_481"; sleep 1.5
echo "pacing with the game gone: $(pacing)"
"$fs_bin" ipc call game status 2>&1 | head -3

step "the log"
sed 's/\x1b\[[0-9;]*m//g' "$log" | grep -E " (WARN|ERROR) |panicked" | grep -v "cliphist\|fcitx\|cursor image\|cursor theme" | cut -c1-260 | sort | uniq -c | sort -rn | head -12
