# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture-pin: pinned pictures (docs/superpowers/specs/2026-12-02-capture.md
# §5) on a real pointer (dev/vpointer.py) and real keys (wtype) over a
# gradient wallpaper with rings drawn on it, read off `screenshot status`'s
# `pins` and the compositor's layer list:
#
# - pinned from the editor in place: a held drag, P, the pin's card on the
#   selection's rect on its own `formalshell:capture-pin` layer at Top;
# - a held drag on the card moving it by the drag, and a wheel notch down
#   zooming it out about the pointer;
# - the pointer on it showing the close button (photographed) and a click
#   on that button closing the pin;
# - `screenshot pin <path>` centring one on the output, the thumbnail
#   menu's Pin row centring a second over a region shot, dragged left of
#   the first (both photographed), no commit from either in 3s at rest with
#   the pointer away;
# - a click on one giving it the keyboard and Escape closing it, `screenshot unpin 0`
#   the other, and both IPC words' errors.
leg_capture_pin_flag="--capture-pin"
leg_capture_pin_order=208
leg_capture_pin_compositors="hyprland"
leg_capture_pin_needs="jq wtype wlrctl python3 convert"
leg_capture_pin_claims="pointer screen=shared"

capture_pin_dir="$shot_dir/capture-pin"

leg_capture_pin_fixture() {
  settings_pin '.screenshot.thumbnailSeconds = 30'
  mkdir -p "$capture_pin_dir"
}

leg_capture_pin_timing() {
  leg_timing 120
}

leg_capture_pin_drive() {
  local script="$shot_dir/capture-pin-drive.sh"
  {
    printf 'vpointer=%q\nd=%q\n' "$PWD/dev/vpointer.py" "$capture_pin_dir"
    cat <<'EOS'
vp() { "$python3_bin" "$vpointer" "$@" > /dev/null 2>&1; }
read -r LW LH <<< "$("$wmctl_bin" -j monitors | "$jq_bin" -r '.[0] | "\((.width / .scale) | round) \((.height / .scale) | round)"')"
to() { vp at "$1" "$2" "$LW" "$LH"; sleep 0.3; }
press() { vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 40 up; sleep 0.4; }
drag() {
  local i steps=()
  for i in 1 2 3 4 5 6 7 8; do
    steps+=(at $(( $1 + ($3 - $1) * i / 8 )) $(( $2 + ($4 - $2) * i / 8 )) "$LW" "$LH" wait 30)
  done
  vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 60 "${steps[@]}" wait 60 up
  sleep 0.5
}
key() { "$wtype_bin" "$@"; sleep 0.35; }
st() { call screenshot status > "$d/$1.json" 2>&1; }
pins() { until_jq "${3:-10}" "$d/$1.json" "$2" call screenshot status; }
# mid <file> <jq rect>: the centre of a rect in that status.
mid() { "$jq_bin" -r "$2 | \"\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)\"" "$d/$1.json"; }
commits() { grep -c '^commit surface=capture-pin ' "$shell_log_path"; }

# A gradient under rings of dots, so a pin's picture reads against the
# desktop it was cut from.
"$convert_bin" -size "${out_w}x${out_h}" gradient:'#f2a65a-#2d5bd0' -fill none -stroke white -strokewidth 6 \
  -draw "circle $(( out_w / 2 )),$(( out_h / 2 )) $(( out_w / 2 + out_h / 3 )),$(( out_h / 2 ))" \
  -draw "circle $(( out_w * 45 / 100 )),$(( out_h * 42 / 100 )) $(( out_w * 45 / 100 + out_h / 8 )),$(( out_h * 42 / 100 ))" \
  "$d/wall.png"
call wallpaper set "$d/wall.png" > /dev/null 2>&1
until_wallpaper "$d/wall.png"
until_settled
to 4 4

# From the editor in place.
x0=$(( LW * 30 / 100 )); y0=$(( LH * 25 / 100 )); x1=$(( LW * 60 / 100 )); y1=$(( LH * 60 / 100 ))
call screenshot annotate "" > /dev/null 2>&1
until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status
sleep 0.3
drag "$x0" "$y0" "$x1" "$y1"
pins held '.editor.open and .editor.where == "place"'
key -k p
pins editor '(.pins | length) == 1 and .pins[0].mapped and .editor.open == false' 15
"$wmctl_bin" -j layers > "$d/editor-layers.json" 2>&1
call screenshot thumbnail dismiss > /dev/null 2>&1
to 4 4
"$grim_bin" "$d/capture-pin-editor.png"

# A drag on the card, then a wheel notch.
read -r cx cy <<< "$(mid editor '.pins[0].rect')"
drag "$cx" "$cy" $(( cx + 150 )) $(( cy + 100 ))
st dragged
read -r cx cy <<< "$(mid dragged '.pins[0].rect')"
to "$cx" "$cy"
vp notch 2
sleep 0.6
st zoomed

# The close button on hover, then a click on it.
read -r cx cy <<< "$(mid zoomed '.pins[0].rect')"
to "$cx" "$cy"
pins hover '.pins[0].hovered' 5
"$grim_bin" "$d/capture-pin-hover.png"
read -r bx by <<< "$(mid hover '.pins[0].close')"
press "$bx" "$by"
pins closed '(.pins | length) == 0' 5

# Over IPC, then off the thumbnail's menu: two at once.
path=$("$jq_bin" -r '.lastPath' "$d/editor.json")
call screenshot pin "$path" > "$d/ipc-reply.txt" 2>&1
call screenshot pin > "$d/ipc-none-reply.txt" 2>&1
call screenshot pin "$d/missing.png" > "$d/ipc-missing-reply.txt" 2>&1
pins ipc '(.pins | length) == 1 and .pins[0].mapped' 5
call screenshot open "" > /dev/null 2>&1
until_jq 15 "$d/wait-region.json" '.overlay.open == true' call screenshot status
sleep 0.3
drag $(( LW * 8 / 100 )) $(( LH * 58 / 100 )) $(( LW * 30 / 100 )) $(( LH * 88 / 100 ))
until_jq 15 "$d/thumb.json" '.capturing == false and .thumbnail.mapped and (.thumbnail.swipe.x | length) < 0.5' call screenshot status
read -r tx ty <<< "$(mid thumb '.thumbnail.rect')"
to "$tx" "$ty"
click right
until_jq 5 "$d/menu.json" '.thumbnail.menu.open and (.thumbnail.menu.rows | all(.rect != null))' call screenshot status
read -r rx ry <<< "$("$jq_bin" -r '.thumbnail.menu.rows[] | select(.id == "pin") | .rect | "\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"' "$d/menu.json")"
"$wlrctl_bin" pointer move $(( rx - tx )) $(( ry - ty )) > /dev/null 2>&1
sleep 0.3
click
pins menu-pin '(.pins | length) == 2 and all(.pins[]; .mapped) and .thumbnail.shown == false' 10
# Both land centred; the second goes left of the first.
read -r cx cy <<< "$(mid menu-pin '.pins[1].rect')"
drag "$cx" "$cy" $(( cx - LW * 30 / 100 )) "$cy"
st two
to 4 4
sleep 0.5
before=$(commits)
sleep 3
echo "$before $(commits)" > "$d/rest-commits.txt"
"$grim_bin" "$d/capture-pin-two.png"

# A click focusing one, Escape closing it; unpin the other.
read -r cx cy <<< "$(mid two '.pins[1].rect')"
# The nested seat has no keyboard until wtype makes one, so the focus
# shows only as the key reaching the clicked pin.
press "$cx" "$cy"
key -k Escape
pins escaped '(.pins | length) == 1' 5
call screenshot unpin 5 > "$d/unpin-bad-reply.txt" 2>&1
call screenshot unpin 0 > "$d/unpin-reply.txt" 2>&1
pins unpinned '(.pins | length) == 0' 5
st final
EOS
  } | write_script "$script"
  wm_exec_once "bash $script"
}

leg_capture_pin_assert() {
  local d="$capture_pin_dir" r
  [ -f "$d/unpinned.json" ] || fail "--capture-pin: the drive did not finish"
  # The editor's pin on the selection, on its own Top layer.
  "$jq_bin" -e --slurpfile h "$d/held.json" '
    .pins[0].rect as $r | $h[0].overlay.selection as $s
    | ([$r.x - $s.x, $r.y - $s.y, $r.width - $s.width, $r.height - $s.height] | map(fabs) | max) <= 2
    and .pins[0].zoom == 1' "$d/editor.json" > /dev/null \
    || fail "--capture-pin: the editor's pin is not on the selection: $("$jq_bin" -c '.pins' "$d/editor.json") over $("$jq_bin" -c '.overlay.selection' "$d/held.json")"
  "$jq_bin" -e '[.[].levels | to_entries[] | select(.key == "2") | .value[] | select(.namespace == "formalshell:capture-pin")] | length == 1' "$d/editor-layers.json" > /dev/null \
    || fail "--capture-pin: no formalshell:capture-pin layer at Top: $("$jq_bin" -c '[.[].levels | to_entries[] | {key, ns: [.value[].namespace]}]' "$d/editor-layers.json")"
  echo "SMOKE_CAPTURE_PIN_EDITOR $d/capture-pin-editor.png"
  # The drag and the wheel.
  "$jq_bin" -e --slurpfile a "$d/editor.json" '
    (.pins[0].rect.x - $a[0].pins[0].rect.x - 150 | fabs) <= 3 and (.pins[0].rect.y - $a[0].pins[0].rect.y - 100 | fabs) <= 3
    and .pins[0].rect.width == $a[0].pins[0].rect.width' "$d/dragged.json" > /dev/null \
    || fail "--capture-pin: the drag did not move the pin by 150,100: $("$jq_bin" -c '.pins[0].rect' "$d/editor.json") then $("$jq_bin" -c '.pins[0].rect' "$d/dragged.json")"
  "$jq_bin" -e --slurpfile a "$d/dragged.json" '
    .pins[0].zoom < 0.9 and .pins[0].rect.width < $a[0].pins[0].rect.width
    and ((.pins[0].rect.x + .pins[0].rect.width / 2) - ($a[0].pins[0].rect.x + $a[0].pins[0].rect.width / 2) | fabs) <= 3' "$d/zoomed.json" > /dev/null \
    || fail "--capture-pin: the wheel did not zoom out about the pointer: $("$jq_bin" -c '.pins[0] | {rect, zoom}' "$d/dragged.json") then $("$jq_bin" -c '.pins[0] | {rect, zoom}' "$d/zoomed.json")"
  echo "capture-pin: drag and zoom ($("$jq_bin" -c '.pins[0] | {rect, zoom}' "$d/zoomed.json"))"
  # Hover and close.
  echo "SMOKE_CAPTURE_PIN_HOVER $d/capture-pin-hover.png"
  [ -f "$d/closed.json" ] && "$jq_bin" -e '(.pins | length) == 0' "$d/closed.json" > /dev/null || fail "--capture-pin: a click on the close button did not close the pin"
  # Over IPC, centred, and the menu's.
  r=$(cat "$d/ipc-reply.txt")
  [[ "$r" != error* ]] || fail "--capture-pin: screenshot pin answered '$r'"
  grep -q '^Too few arguments' "$d/ipc-none-reply.txt" || fail "--capture-pin: a pin with no path answered '$(cat "$d/ipc-none-reply.txt")'"
  grep -q '^error' "$d/ipc-missing-reply.txt" || fail "--capture-pin: a pin of a missing file answered '$(cat "$d/ipc-missing-reply.txt")'"
  "$jq_bin" -e --argjson lw "$logical_w" --argjson lh "$logical_h" '
    .pins[0].rect as $r | (($r.x + $r.width / 2) - $lw / 2 | fabs) <= 2 and (($r.y + $r.height / 2) - $lh / 2 | fabs) <= 2' "$d/ipc.json" > /dev/null \
    || fail "--capture-pin: the IPC pin is not centred: $("$jq_bin" -c '.pins[0].rect' "$d/ipc.json")"
  "$jq_bin" -e '.pins[1].path == .lastPath and .pins[1].rect.x + .pins[1].rect.width <= .pins[0].rect.x + 4' "$d/two.json" > /dev/null || fail "--capture-pin: the menu's Pin did not pin the thumbnail's shot, or the drag left it over the first: $("$jq_bin" -c '{pins, lastPath}' "$d/two.json")"
  read -r a b < "$d/rest-commits.txt"
  [ "$a" = "$b" ] || fail "--capture-pin: two pins at rest committed $((b - a)) frames in 3s"
  echo "SMOKE_CAPTURE_PIN_TWO $d/capture-pin-two.png"
  # Escape and unpin.
  "$jq_bin" -e --slurpfile t "$d/two.json" '(.pins | length) == 1 and .pins[0].rect == $t[0].pins[0].rect' "$d/escaped.json" > /dev/null \
    || fail "--capture-pin: Escape after a click did not close the clicked pin: $("$jq_bin" -c '[.pins[] | .rect]' "$d/escaped.json")"
  "$jq_bin" -e '(.pins | length) == 0' "$d/unpinned.json" > /dev/null || fail "--capture-pin: unpin 0 left $("$jq_bin" -c '[.pins[] | .rect]' "$d/unpinned.json") ($(cat "$d/unpin-reply.txt"))"
  grep -q '^error' "$d/unpin-bad-reply.txt" || fail "--capture-pin: unpin of no pin answered '$(cat "$d/unpin-bad-reply.txt")'"
  echo "capture-pin: editor, drag, zoom, close, IPC, menu, Escape, unpin"
}
