#!/bin/bash
# Direct scanout on g815's real screens: hostscanout-run.sh as a rig slot
# user, in a logind session started on tty3 and switched to, so formalwm
# (--tty) gets the DRM devices through logind. Refuses while anyone has a
# graphical session on seat0: the screens are theirs. Prints per game which
# frames reached the primary plane (zero-copy), what a toast over the game
# did to that, and the frame rate with scanout on and off. Back on tty1 at
# the end, which is the greeter. Screenshots come back to wm/target/hostscanout/.
#   wm/dev/hostscanout.sh            FWM_SLOT names the slot user (fstest4)
set -euo pipefail
slot=${FWM_SLOT:-fstest4}
here=$(cd "$(dirname "$0")" && pwd)
sdk=${FWM_SHOJIWM:-$HOME/Developer/ShojiWM-wt/rs-sdk}
scp -q "$here/testgame.py" "$here/hostscanout-run.sh" "$sdk/dev/rig/shoji-ipc" g815:/tmp/
ssh g815 bash -s -- "$slot" <<'REMOTE'
set -u
slot=$1; dir=/home/$slot/gametest-runs
busy=$(loginctl list-sessions --no-legend | awk '$4 == "seat0" && $3 != "greeter" {print $3}')
if [ -n "$busy" ]; then echo "seat0 has a session of $busy; log it out first"; exit 1; fi
sudo -n -u "$slot" mkdir -p "$dir"
for f in testgame.py hostscanout-run.sh shoji-ipc; do sudo -n -u "$slot" cp "/tmp/$f" "$dir/$f"; done
sudo -n -u "$slot" tee "$dir/owner-settings.json" < "$HOME/.config/formalwm/settings.json" >/dev/null
sudo -n -u "$slot" tee "$dir/owner-host.json" < "$HOME/.config/formalwm/host.json" >/dev/null
sudo -n -u "$slot" tee "$dir/owner-shell.json" < "$HOME/.config/formalshell/settings.json" >/dev/null
sudo -n systemctl reset-failed fwm-scanout.service 2>/dev/null
sudo -n systemd-run --quiet --unit=fwm-scanout --uid="$slot" -p PAMName=login \
  -p TTYPath=/dev/tty3 -p StandardInput=tty -p StandardOutput=journal -p StandardError=journal \
  -p TTYReset=yes -p TTYVHangup=yes -p RuntimeMaxSec=300 \
  -p Environment=XDG_SESSION_TYPE=wayland -p Environment=XDG_SESSION_CLASS=user \
  -p Environment=HOME=/home/$slot -p WorkingDirectory=/home/$slot \
  bash "$dir/hostscanout-run.sh"
sudo -n chvt 3
start=$(date +%s)
while systemctl is-active --quiet fwm-scanout.service; do
  sleep 2
  [ $(( $(date +%s) - start )) -lt 300 ] || break
done
sudo -n chvt 1
sudo -n journalctl -u fwm-scanout.service --since "@$start" -o cat --no-pager
REMOTE
run=$(ssh g815 "sudo -n -u $slot bash -c 'ls -td ~/scanout-runs/*/ | head -1'")
mkdir -p "$here/../target/hostscanout"
ssh g815 "sudo -n -u $slot tar -C $run -cf - --wildcards '*.png'" | tar -C "$here/../target/hostscanout" -xf -
echo "screenshots: $here/../target/hostscanout"
