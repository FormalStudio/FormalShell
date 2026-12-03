#!/bin/bash
# A stand-in game on g815's own GPU and installed packages, away from the
# owner's session: testgame.py (SDL2) in the installed formalwm, nested in a
# rig slot user's headless labwc with the installed shell on a private bus.
# Prints, per step, what the compositor, the shell and the game each say: an
# X11 game at 640x480 scaled up to the output with the pointer mapped into
# it, low-latency pacing while it has the screen, a normal notification held
# back and a critical one shown, Steam's toast as an X11 window resting in
# the corner without the keyboard, and a Wayland game. Screenshots come back
# to wm/target/hostgame/. Direct scanout is not read here: the nested
# backend has no plane.
#   wm/dev/hostgame.sh            FWM_SLOT names the slot user (fstest4)
set -euo pipefail
slot=${FWM_SLOT:-fstest4}
here=$(cd "$(dirname "$0")" && pwd)
sdk=${FWM_SHOJIWM:-$HOME/Developer/ShojiWM-wt/rs-sdk}
scp -q "$here/testgame.py" "$here/hostgame-run.sh" "$sdk/dev/rig/shoji-ipc" g815:/tmp/
ssh g815 bash -s -- "$slot" <<'REMOTE'
slot=$1; dir=/home/$slot/gametest-runs
sudo -n -u "$slot" mkdir -p "$dir"
for f in testgame.py hostgame-run.sh shoji-ipc; do sudo -n -u "$slot" cp "/tmp/$f" "$dir/$f"; done
sudo -n -u "$slot" tee "$dir/owner-settings.json" < "$HOME/.config/formalwm/settings.json" >/dev/null
sudo -n -u "$slot" tee "$dir/owner-host.json" < "$HOME/.config/formalwm/host.json" >/dev/null
sudo -n -u "$slot" tee "$dir/owner-shell.json" < "$HOME/.config/formalshell/settings.json" >/dev/null
sudo -n -u "$slot" -i bash "$dir/hostgame-run.sh" 2>&1
REMOTE
mkdir -p "$here/../target/hostgame"
ssh g815 "sudo -n -u $slot tar -C /home/$slot/gametest-runs/run -cf - 01-x11-game.png 02-notifications.png 03-toast.png 04-wayland-game.png" | tar -C "$here/../target/hostgame" -xf -
echo "screenshots: $here/../target/hostgame"
