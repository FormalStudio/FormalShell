#!/bin/bash
# Direct scanout, tearing, VRR, a 120 Hz output and auto HDR on g815's real
# screens: hostscanout-run.sh as a rig slot user, in a logind session started
# on tty3 and switched to, so formalwm (--tty) gets the DRM devices through
# logind. Holds /tmp/formalwm-seat.lock on g815 for the run and switches back
# to the VT that was in front. Refuses while someone has a graphical session
# on seat0 unless FWM_TAKE_SEAT=1: the screens are theirs, and theirs again
# after. FWM_BIN, FS_BIN and FWM_PROBE name a formalwm, a formalshell launcher
# and a frameprobe on g815 to run instead of the installed ones; FWM_PROBE
# defaults to the fwm-frameprobe dev/rig.sh built beside FWM_BIN. Prints PASS or
# FAIL per step off the core's own state; the run comes back to
# wm/target/hostscanout-runs/<time>/.
#   wm/dev/hostscanout.sh            FWM_SLOT names the slot user (fstest4)
set -euo pipefail
slot=${FWM_SLOT:-fstest4}
here=$(cd "$(dirname "$0")" && pwd)
scp -q "$here/testgame.py" "$here/hostscanout-run.sh" "$here/shoji-ipc" g815:/tmp/
# ssh joins its arguments into one command line, where an empty one is lost.
ssh g815 bash -s -- "$(printf '%q ' "$slot" "${FWM_TAKE_SEAT:-0}" "${FWM_BIN:-}" "${FS_BIN:-}" "${FWM_PROBE:-}")" <<'REMOTE'
set -u
slot=$1 take=$2 wm_bin=$3 fs_bin=$4 probe=$5; dir=/home/$slot/gametest-runs
exec 9>/tmp/formalwm-seat.lock
flock 9
busy=$(loginctl list-sessions --no-legend | awk '$4 == "seat0" && $3 != "greeter" {print $3}')
if [ -n "$busy" ] && [ "$take" != 1 ]; then echo "seat0 has a session of $busy; log it out first or set FWM_TAKE_SEAT=1"; exit 1; fi
front=$(sed 's/^tty//' /sys/class/tty/tty0/active)
sudo -n -u "$slot" mkdir -p "$dir"
for f in testgame.py hostscanout-run.sh shoji-ipc; do sudo -n -u "$slot" cp "/tmp/$f" "$dir/$f"; done
sudo -n -u "$slot" rm -f "$dir/frameprobe"
[ -z "$probe" ] && [ -n "$wm_bin" ] && probe=$(dirname "$wm_bin")/fwm-frameprobe
[ -x "$probe" ] && sudo -n -u "$slot" cp "$probe" "$dir/frameprobe"
sudo -n -u "$slot" tee "$dir/owner-settings.json" < "$HOME/.config/formalwm/settings.json" >/dev/null
sudo -n -u "$slot" tee "$dir/owner-host.json" < "$HOME/.config/formalwm/host.json" >/dev/null
sudo -n -u "$slot" tee "$dir/owner-shell.json" < "$HOME/.config/formalshell/settings.json" >/dev/null
sudo -n systemctl reset-failed fwm-scanout.service 2>/dev/null
sudo -n systemd-run --quiet --unit=fwm-scanout --uid="$slot" -p PAMName=login \
  -p TTYPath=/dev/tty3 -p StandardInput=tty -p StandardOutput=journal -p StandardError=journal \
  -p TTYReset=yes -p TTYVHangup=yes -p RuntimeMaxSec=420 \
  -p Environment=XDG_SESSION_TYPE=wayland -p Environment=XDG_SESSION_CLASS=user \
  -p Environment=HOME=/home/$slot -p WorkingDirectory=/home/$slot \
  ${wm_bin:+-p Environment=FWM_BIN=$wm_bin} ${fs_bin:+-p Environment=FS_BIN=$fs_bin} \
  bash "$dir/hostscanout-run.sh"
sudo -n chvt 3
start=$(date +%s)
while systemctl is-active --quiet fwm-scanout.service; do
  sleep 2
  [ $(( $(date +%s) - start )) -lt 420 ] || break
done
sudo -n chvt "$front"
REMOTE
dest=$here/../target/hostscanout-runs/$(date +%Y%m%d-%H%M%S)
mkdir -p "$dest"
ssh g815 "sudo -n -u $slot bash -c 'cd \$(ls -td ~/scanout-runs/*/ | head -1) && tar -cf - *.png *.out *.jsonl switch run.txt marks log/latest.log stdout.log shell.log 2>/dev/null'" | tar -C "$dest" -xf -
cat "$dest/run.txt"
echo "run: $dest"
