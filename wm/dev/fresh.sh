#!/bin/bash
# Builds, tests and lints the committed branch from a clone of it on
# g815 with nothing beside it: no ShojiWM checkout, an empty target
# directory and an empty cargo home, so every crate comes from Cargo.lock
# over the network. Leaves nothing behind on either side.
#   wm/dev/fresh.sh
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
shell=$(dirname "$here")
clone="$shell-fresh-$$"
dir=build/fwm-fresh-$$
trap 'rm -rf "$clone"; ssh g815 "rm -rf $dir"' EXIT
git clone --quiet --depth 1 --single-branch --branch "$(git -C "$shell" branch --show-current)" "file://$shell" "$clone"
echo "clone at $(git -C "$clone" log -1 --format='%h %s')"
ssh g815 "mkdir -p $dir/src"
rsync -a --exclude .git "$clone/wm" "$clone/crates" "g815:$dir/src/"
ssh g815 "bash -s -- $dir" <<'REMOTE'
set -euo pipefail
cd "$HOME/$1/src/wm"
export CARGO_HOME=$HOME/$1/cargo CARGO_TARGET_DIR=$HOME/$1/target
run() {
  local status=0
  cargo "$@" 2>&1 | grep -aE "^(warning|error)|test result|Finished|panicked" || status=${PIPESTATUS[0]}
  echo "cargo $1: exit $status"
  return "$status"
}
echo "== build"; run build --locked --profile release-fast -p formalwm
echo "== test"; run test --locked --profile release-fast --workspace
echo "== clippy"; run clippy --locked --profile release-fast --workspace --all-targets -- -D warnings
ls -la "$CARGO_TARGET_DIR/release-fast/formalwm"
REMOTE
