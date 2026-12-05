# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, iso_home, the *_bin paths and fail()
# --render-memory (rides --backend gpu): what the GPU path holds at rest,
# read off `debug dump`'s `render.memory`, with the desktop clock on over a
# wallpaper of the leg's own. At rest, and again once a crossfade to a
# second wallpaper has landed:
# - no more dmabufs exported than one per backdrop and two per other
#   surface drawing on the GPU;
# - the desktop clock's canvas no larger than its box (`desktopClock`'s
#   rect) grown by 8 logical pixels each side, at the output's scale;
# - no fade target (`scratch` null), and no backdrop holding a picture
#   texture or a dmabuf: a wallpaper at rest is one shm buffer;
# and after five forced repaints of the clock (settings.json retargeted
# to five inks, each a new frosted bitmap) no more pictures with textures
# of their own than before them.
leg_render_memory_flag="--render-memory"
leg_render_memory_order=113
leg_render_memory_needs="convert jq"
leg_render_memory_claims="wallpaper desktopClock"

render_memory_dir="$shot_dir/render-memory"
render_memory_results="$render_memory_dir/results.txt"

leg_render_memory_validate() {
  if [ "$(leg_arg backend 2> /dev/null)" != gpu ]; then
    echo "usage: $0 --render-memory --backend gpu" >&2
    exit 1
  fi
}

leg_render_memory_fixture() {
  settings_pin '.desktopClock.enabled = true'
  mkdir -p "$render_memory_dir" "$iso_home/.local/state/formalshell"
  $convert_bin -size "${out_w}x${out_h}" gradient:'#1c2a3a-#3a5a7a' "$render_memory_dir/first.png"
  $convert_bin -size "${out_w}x${out_h}" gradient:'#3a2a1c-#7a5a3a' "$render_memory_dir/second.png"
  printf '{"wallpaper": "%s"}\n' "$render_memory_dir/first.png" > "$iso_home/.local/state/formalshell/state.json"
}

leg_render_memory_timing() {
  leg_timing 120
}

leg_render_memory_drive() {
  local script="$shot_dir/render-memory-drive.sh"
  write_script "$script" <<EOF
#!/usr/bin/env bash
out="$render_memory_results"
: > "\$out"
dump() {
  until_settled
  sleep 2
  $ipc call debug dump > "$render_memory_dir/\$1.json" 2>&1
  "$grim_bin" "$render_memory_dir/\$1.png" > /dev/null 2>&1
}
until_jq 30 "$render_memory_dir/started.json" '.render.reason != "the GPU is starting"' call debug dump
until_wallpaper "$render_memory_dir/first.png"
until_jq 20 "$render_memory_dir/clock.json" '.desktopClock | length > 0 and all(.enabled and .commits > 0)' call debug dump
dump rest
for ink in '#ff0000' '#00ff00' '#0000ff' '#ffff00' '#00ffff'; do
  settings_retarget ".desktopClock.color = \"\$ink\""
  sleep 1.5
done
dump repainted
$ipc call wallpaper set "$render_memory_dir/second.png" > /dev/null 2>&1
until_wallpaper "$render_memory_dir/second.png"
sleep 3
dump faded
echo done >> "\$out"
EOF
  wm_exec_once "bash $script"
}

# The at-rest claims on one dump, failing with the phase named.
_render_memory_rest() {
  local phase=$1 path="$render_memory_dir/$1.json" scale=${out_scale:-1}
  "$jq_bin" -e '.render.backend == "gpu" and (.render.memory | type) == "object"' "$path" > /dev/null \
    || fail "--render-memory: $phase: not drawing on the GPU: $("$jq_bin" -c '.render | del(.memory)' "$path" 2> /dev/null)"
  local m=".render.memory"
  echo "SMOKE_RENDER_MEMORY_$(echo "$phase" | tr '[:lower:]' '[:upper:]') $("$jq_bin" -c "$m | {totalBytes, device, tileBytes, scratch, ownPictures, exports, backdrops, surfaces: [.surfaces[] | select(.gpu) | {name, canvas, dmabufs}]}" "$path")"
  "$jq_bin" -e "$m | .exports.count <= (.backdrops | length) + 2 * ([.surfaces[] | select(.gpu and .canvasBytes > 0)] | length)" "$path" > /dev/null \
    || fail "--render-memory: $phase: $("$jq_bin" -c "$m.exports" "$path") exported past one per backdrop and two per surface"
  "$jq_bin" -e "$m.scratch == null" "$path" > /dev/null \
    || fail "--render-memory: $phase: the fade target is still held at rest: $("$jq_bin" -c "$m.scratch" "$path")"
  "$jq_bin" -e "$m.backdrops | length > 0 and all(.pictures == 0 and .dmabufs == 0)" "$path" > /dev/null \
    || fail "--render-memory: $phase: a backdrop holds GPU pictures or dmabufs at rest: $("$jq_bin" -c "$m.backdrops" "$path")"
  "$jq_bin" -e --argjson k "$scale" "
    (.desktopClock[0].rect) as \$r
    | [$m.surfaces[] | select(.name == \"desktop-clock\")] as \$c
    | (\$c | length) == 1
      and \$c[0].canvas[0] <= ((\$r[2] + 16) * \$k | ceil)
      and \$c[0].canvas[1] <= ((\$r[3] + 16) * \$k | ceil)
  " "$path" > /dev/null \
    || fail "--render-memory: $phase: the desktop clock's canvas $("$jq_bin" -c "[$m.surfaces[] | select(.name == \"desktop-clock\") | .canvas]" "$path") is past its box $("$jq_bin" -c '.desktopClock[0].rect' "$path") at $scale"
}

leg_render_memory_assert() {
  grep -qx done "$render_memory_results" 2> /dev/null || fail "--render-memory: the drive never finished"
  local phase
  for phase in rest repainted faded; do
    [ -s "$render_memory_dir/$phase.json" ] || fail "--render-memory: no $phase dump"
    echo "SMOKE_RENDER_MEMORY_FRAME_$(echo "$phase" | tr '[:lower:]' '[:upper:]') $render_memory_dir/$phase.png"
  done
  _render_memory_rest rest
  _render_memory_rest faded
  local before after
  before=$("$jq_bin" '.render.memory.ownPictures.count' "$render_memory_dir/rest.json")
  after=$("$jq_bin" '.render.memory.ownPictures.count' "$render_memory_dir/repainted.json")
  echo "SMOKE_RENDER_MEMORY_REPAINTS own pictures $before then $after"
  [ "$after" -le "$before" ] || fail "--render-memory: five clock repaints left $after pictures with textures of their own, $before before them"
}
