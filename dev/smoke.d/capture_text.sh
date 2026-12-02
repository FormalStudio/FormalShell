# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture-text drives the capture overlay's text mode
# (docs/superpowers/specs/2026-12-02-capture.md §9) on a real pointer
# (dev/vpointer.py, wlrctl) and real keys (wtype), over two foot windows:
# one printing three known lines in monospace 20, the other a flat field
# with its cursor hidden.
#
# - `capture text` opening the overlay with the Text segment picked, a
#   parked pointer raising its tooltip, and a real drag over the text
#   window: the clipboard holding the three lines word for word, one
#   "TEXT COPIED" toast naming the first line and the count, no file in
#   the screenshot directory and no thumbnail;
# - a window click on the flat window in text mode: "NO TEXT FOUND", the
#   clipboard as it was;
# - `screenshot open ""` then T, and a click on the text window: its text
#   again;
# - a `screenshot full` shot's thumbnail menu (photographed) and a real
#   click on its Copy text row: the same lines off the saved file.
#
# Photographed: the overlay in text mode, its tooltip, the drag held, and
# the thumbnail's menu.
leg_capture_text_flag="--capture-text"
leg_capture_text_order=208
leg_capture_text_compositors="hyprland"
leg_capture_text_needs="jq foot wtype wlrctl python3 wl-copy wl-paste"
leg_capture_text_claims="pointer clipboard screen=shared"

capture_text_dir="$shot_dir/capture-text"
capture_text_lines=("quick brown foxes jump" "over the sandy river" "seven green parrots")
capture_text_frames=(capture-text-overlay capture-text-tooltip capture-text-drag capture-text-menu)

leg_capture_text_fixture() {
  settings_pin '.screenshot.windowShadow = false'
}

leg_capture_text_timing() {
  leg_timing 110
}

leg_capture_text_drive() {
  local script="$shot_dir/capture-text-drive.sh"
  mkdir -p "$capture_text_dir"
  {
    printf 'vpointer=%q\nd=%q\n' "$PWD/dev/vpointer.py" "$capture_text_dir"
    printf 'lines=%q\n' "$(printf '%s\\n' "${capture_text_lines[@]}")"
    cat <<'EOS'
vp() { "$python3_bin" "$vpointer" "$@" > /dev/null 2>&1; }
read -r LW LH <<< "$("$wmctl_bin" -j monitors | "$jq_bin" -r '.[0] | "\((.width / .scale) | round) \((.height / .scale) | round)"')"
to() { vp at "$1" "$2" "$LW" "$LH"; sleep 0.15; }
press() { vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 40 up; sleep 0.4; }
# drag x0 y0 x1 y1 [shot]: the button held from one point to the other in
# steps, <shot> photographed before it lets go.
drag() {
  local i steps=()
  for i in 1 2 3 4 5 6; do steps+=(at $(( $1 + ($3 - $1) * i / 6 )) $(( $2 + ($4 - $2) * i / 6 )) "$LW" "$LH" wait 30); done
  if [ -n "${5:-}" ]; then
    vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 60 "${steps[@]}" wait 1500 up &
    sleep 1
    "$grim_bin" "$5"
    wait
  else
    vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 60 "${steps[@]}" wait 60 up
  fi
  sleep 0.5
}
key() { "$wtype_bin" -k "$1"; sleep 0.4; }
st() { call screenshot status > "$d/$1.json" 2>&1; }
ready() { until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status; sleep 0.3; }
read_done() { until_jq 25 "$d/$1.json" '.capturing == false' call capture status; }
clip() { "$wl_paste_bin" --no-newline > "$d/$1.txt" 2>/dev/null || true; }
files() { find "$("$jq_bin" -r .output.directory "$d/start.json")" -type f 2>/dev/null | sort > "$d/$1.txt"; }
toasts() { call debug dump | "$jq_bin" '[.toasts[] | {summary, body}]' > "$d/$1.json" 2>&1; }

"$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot_bin --app-id=formalshell-capture-text --font=monospace:size=20 --override=pad=24x24 sh -c 'printf \"\\033[?25l$lines\"; sleep 300']==])" > /dev/null 2>&1
until_window formalshell-capture-text 10
"$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot_bin --app-id=formalshell-capture-flat sh -c 'printf \"\\033[?25l\"; sleep 300']==])" > /dev/null 2>&1
until_window formalshell-capture-flat 10
sleep 1.5
"$wmctl_bin" -j clients > "$d/clients.json" 2>&1
box() { "$jq_bin" -r --arg c "$1" '[.[] | select(.class == $c)][0] | "\(.at[0]) \(.at[1]) \(.size[0]) \(.size[1])"' "$d/clients.json"; }
read -r tx ty tw th <<< "$(box formalshell-capture-text)"
read -r fx fy fw fh <<< "$(box formalshell-capture-flat)"
"$wl_copy_bin" 'capture text sentinel'
st start
files files-before

# capture text: the overlay in its text mode, a drag over the text window.
call capture text > "$d/text-reply.txt" 2>&1
ready
st open
call capture status > "$d/open-capture.json" 2>&1
read -r bx by <<< "$("$jq_bin" -r '.overlay.buttons.text | "\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"' "$d/open.json")"
to "$bx" "$by"
sleep 0.9
"$grim_bin" "$d/capture-text-tooltip.png"
to $(( tx + tw / 2 )) $(( ty + th / 2 ))
sleep 0.3
"$grim_bin" "$d/capture-text-overlay.png"
drag $(( tx + 6 )) $(( ty + 6 )) $(( tx + tw - 6 )) $(( ty + th - 6 )) "$d/capture-text-drag.png"
read_done drag
clip drag
toasts drag-toasts
st drag-shot
files files-after

# A window click on the flat window: nothing to read.
"$wl_copy_bin" 'capture text sentinel'
call notifications dismissAll > /dev/null 2>&1
sleep 0.6
call screenshot open text > /dev/null 2>&1
ready
press $(( fx + fw / 2 )) $(( fy + fh / 2 ))
read_done empty
clip empty
toasts empty-toasts

# The T key, then a click on the text window, the empty read's toast
# gone first: the freeze carries whatever sits over the window.
"$wl_copy_bin" 'capture text sentinel'
call notifications dismissAll > /dev/null 2>&1
sleep 0.6
call screenshot open "" > /dev/null 2>&1
ready
key t
st key-t
press $(( tx + tw / 2 )) $(( ty + th / 2 ))
read_done window
clip window

# The thumbnail's Copy text, off a saved shot.
"$wl_copy_bin" 'capture text sentinel'
call notifications dismissAll > /dev/null 2>&1
sleep 0.6
call screenshot full > /dev/null 2>&1
until_jq 15 "$d/thumb.json" '.capturing == false and .thumbnail.shown and .thumbnail.mapped and (.thumbnail.swipe.x | length) < 0.5' call screenshot status
read -r cx cy < <("$jq_bin" -r '.thumbnail.rect | "\(.x + (.width / 2 | floor)) \(.y + (.height / 2 | floor))"' "$d/thumb.json")
park "$cx" "$cy"
sleep 0.4
click right
until_jq 5 "$d/thumb-menu.json" '.thumbnail.menu.open and (.thumbnail.menu.rows | all(.rect != null))' call screenshot status
"$grim_bin" "$d/capture-text-menu.png"
read -r rx ry < <("$jq_bin" -r '.thumbnail.menu.rows[] | select(.id == "copyText") | .rect | "\(.x + (.width / 2 | floor)) \(.y + (.height / 2 | floor))"' "$d/thumb-menu.json")
"$wlrctl_bin" pointer move $(( rx - cx )) $(( ry - cy )) > /dev/null 2>&1
sleep 0.3
click
sleep 0.3
read_done thumb-read
clip thumb
call screenshot thumbnail dismiss > /dev/null 2>&1
EOS
  } | write_script "$script"
  wm_exec_once "bash $script"
}

leg_capture_text_assert() {
  local d=$capture_text_dir want got name f
  for name in "${capture_text_frames[@]}"; do
    [ -s "$d/$name.png" ] || fail "--capture-text: no $name frame"
    f=${name#capture-text-}
    echo "SMOKE_CAPTURE_TEXT_FRAME_${f^^} $d/$name.png"
  done
  for f in start open open-capture drag drag-shot drag-toasts empty empty-toasts key-t window thumb thumb-menu thumb-read; do
    [ -s "$d/$f.json" ] || fail "--capture-text: no status at $d/$f.json"
  done
  # Word for word, whitespace aside.
  words() { tr -s '[:space:]' ' ' < "$1" | sed 's/^ //; s/ $//'; }
  want=$(printf '%s\n' "${capture_text_lines[@]}" | tr -s '[:space:]' ' ' | sed 's/ $//')

  expect_jq "$d/open.json" '.overlay.open and .overlay.scope == "text" and (.overlay.buttons | has("text"))' "--capture-text: capture text did not open the overlay in text mode" .overlay
  expect_jq "$d/open-capture.json" '.capturing == true and .mode == "text"' "--capture-text: capture status did not report the text mode"
  expect_jq "$d/drag.json" '.lastError == "" and .lastCancelled == false' "--capture-text: the drag's read failed"
  got=$(words "$d/drag.txt")
  echo "drag read: '$got'"
  [ "$got" = "$want" ] || fail "--capture-text: the drag put '$got' on the clipboard, not '$want'"
  expect_jq "$d/drag-toasts.json" "[.[] | select(.summary == \"TEXT COPIED\" and (.body | startswith(\"${capture_text_lines[0]}\")) and (.body | endswith(\"(3 lines)\")))] | length == 1" \
    "--capture-text: no one TEXT COPIED toast naming the first line and the count" .
  cmp -s "$d/files-before.txt" "$d/files-after.txt" || fail "--capture-text: the text mode wrote a file: $(diff "$d/files-before.txt" "$d/files-after.txt" | tr '\n' ' ')"
  expect_jq "$d/drag-shot.json" '.thumbnail.shown == false and .capturing == false and .overlay.open == false' "--capture-text: the text mode left a thumbnail or the overlay up" '{thumbnail: .thumbnail.shown, overlay: .overlay.open}'

  expect_jq "$d/empty.json" '.lastError == "" and .lastText == ""' "--capture-text: the flat window did not read as no text"
  expect_jq "$d/empty-toasts.json" 'any(.[]; .summary == "NO TEXT FOUND")' "--capture-text: no NO TEXT FOUND toast for the flat window" .
  [ "$(cat "$d/empty.txt")" = "capture text sentinel" ] || fail "--capture-text: an empty read changed the clipboard to '$(cat "$d/empty.txt")'"

  expect_jq "$d/key-t.json" '.overlay.scope == "text"' "--capture-text: T did not pick the text mode" .overlay.scope
  got=$(words "$d/window.txt")
  [ "$got" = "$want" ] || fail "--capture-text: the window click put '$got' on the clipboard, not '$want'"

  expect_jq "$d/thumb-menu.json" '[.thumbnail.menu.rows[].id] == ["edit", "copy", "copyText", "pin", "folder", "delete", "close"]' "--capture-text: the thumbnail menu has no Copy text row" '[.thumbnail.menu.rows[].id]'
  expect_jq "$d/thumb-read.json" '.lastError == ""' "--capture-text: the thumbnail's Copy text failed"
  got=$(words "$d/thumb.txt")
  echo "thumbnail read: '$got'"
  case " $got " in
    *" $want "*) : ;;
    *) fail "--capture-text: the thumbnail's Copy text put '$got' on the clipboard, without '$want'" ;;
  esac

}
