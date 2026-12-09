#!/bin/bash
# Runs a scripted session (dev/session.sh, or the script named) on a g815
# rig slot through dev/remote.sh, against the last formalwm dev/rig.sh
# built for this checkout, and brings its screenshots and log back to
# wm/target/rig/.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
shell=$(dirname "$here")
id=$(basename "$shell")-$$
out=/tmp/fwm-rig-$id
status=0
FS_RIG=g815 "$shell/dev/remote.sh" run "FWM_BIN=${FWM_BIN:-/tmp/fwm-bin-$(basename "$shell")/formalwm} FWM_OUT=$out \
  FWM_TIMEOUT=${FWM_TIMEOUT:-240} FWM_SHELL=${FWM_SHELL:-} FWM_HOST=${FWM_HOST:-} FWM_TIMING=${FWM_TIMING:-} \
  FWM_KEYS=${FWM_KEYS:-} FWM_LOCKED=${FWM_LOCKED:-} FWM_SCALE=${FWM_SCALE:-1} bash wm/dev/guest.sh ${1:-session.sh}" || status=$?
mkdir -p "$here/target/rig"
rsync -a --delete "g815:$out/" "$here/target/rig/" || true
ssh g815 "sudo -n rm -rf $out"
echo "screenshots and log: $here/target/rig (exit $status)"
exit "$status"
