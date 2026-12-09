#!/bin/bash
# Builds and tests formalwm on g815 as its owner: copies wm/ and
# crates/fs-wm-proto to ~/build/fwm/<checkout>/ there, laid out as here so
# the path between them holds, and runs cargo in it. FWM_SHOJIWM names a
# ShojiWM checkout to build against instead of the rev the manifest pins
# (it goes along to ShojiWM/ beside it, so
# `--manifest-path ../ShojiWM/Cargo.toml` runs its own tests). After a
# build the binaries go to /tmp/fwm-bin-<checkout>/, where dev/check.sh's
# slot user runs them.
#   wm/dev/rig.sh build --profile release-fast -p formalwm -p fwm-hand
#   wm/dev/rig.sh test -p formalwm-core
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
shell=$(dirname "$here")
name=$(basename "$shell")
base=build/fwm/$name
ssh g815 "mkdir -p $base/crates $base/ShojiWM"
rsync -a --delete --exclude target "$here/" "g815:$base/wm/"
rsync -a --delete --exclude target "$shell/crates/fs-wm-proto/" "g815:$base/crates/fs-wm-proto/"
patch=()
if [ -n "${FWM_SHOJIWM:-}" ]; then
  rsync -a --delete --exclude target --exclude .git --exclude node_modules --exclude /docs --exclude /dist \
    "$FWM_SHOJIWM/" "g815:$base/ShojiWM/"
  for crate in shojiwm_rs shojiwm_lib; do
    patch+=(--config "patch.'https://github.com/FormalSnake/ShojiWM.git'.$crate.path='../ShojiWM/src/$crate'")
  done
fi
# After the subcommand: cargo hands an external one (clippy) no global --config.
ssh g815 "bash -s -- $(printf '%q ' "$base" "$name" "$1" ${patch[@]+"${patch[@]}"} "${@:2}")" <<'REMOTE'
set -euo pipefail
base=$1 name=$2; shift 2
cd "$HOME/$base/wm"
status=0
cargo "$@" || status=$?
bin=/tmp/fwm-bin-$name
if [ "$status" = 0 ] && [ -d target/release-fast ]; then
  mkdir -p "$bin" && chmod 755 "$bin"
  for f in formalwm fwm-hand fwm-layer fwm-drag fwm-frameprobe; do
    [ -x "target/release-fast/$f" ] && install -m 755 "target/release-fast/$f" "$bin/$f"
  done
  ls -la "$bin"
fi
exit "$status"
REMOTE
