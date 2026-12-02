# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture-window: a window shot taking one frame of the window itself
# (docs/superpowers/specs/2026-12-02-capture.md §3) rather than the
# freeze's pixels, on a real pointer (dev/vpointer.py) over three floating
# foot windows of known colours: A red, B blue floated over A's right half,
# C green hung off the output's right edge. Each shot is a click on the
# window's visible part through `screenshot open ""`, read off `screenshot
# status`'s `lastWindow` and the file:
#
# - `screenshot.windowShadow` on (the default): A's frame on a transparent
#   margin, the margin's corner clear and the band under the window
#   carrying the cast, A's covered part red;
# - settings.json retargeted to `windowShadow: false`: A's frame bare at
#   the window's size, its covered part red; C at its whole size with the
#   part past the output's edge green;
# - `debug windowFrames false` (the compositor offering no frame): A cut
#   out of the freeze at its box, `lastWindow` `crop`, B's blue over the
#   covered part.
leg_capture_window_flag="--capture-window"
leg_capture_window_order=205
leg_capture_window_claims="screen=shared"
leg_capture_window_needs="file jq foot wlrctl python3 convert"

leg_capture_window_fixture() {
  settings_pin '.screenshot.thumbnail = false'
}

capture_window_vpointer="$PWD/dev/vpointer.py"
capture_window_dir="$shot_dir/capture-window"

leg_capture_window_timing() {
  leg_timing 90
}

leg_capture_window_drive() {
  local script="$shot_dir/capture-window-drive.sh"
  mkdir -p "$capture_window_dir"
  {
    printf 'vpointer=%q\nd=%q\nfoot=%q\n' "$capture_window_vpointer" "$capture_window_dir" "$foot_bin"
    cat <<'EOS'
vp() { "$python3_bin" "$vpointer" "$@" > /dev/null 2>&1; }
read -r LW LH <<< "$("$wmctl_bin" -j monitors | "$jq_bin" -r '.[0] | "\((.width / .scale) | round) \((.height / .scale) | round)"')"
press() { vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 40 up; sleep 0.4; }
ready() { until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status; sleep 0.3; }
settled() { until_jq 20 "$d/$1.json" '.capturing == false' call screenshot status; }
# win <name> <colour> <x> <y> <w> <h>: a floating foot of that background.
win() {
  local sel="window = 'class:^(formalshell-shot-$1)\$'"
  "$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot --app-id=formalshell-shot-$1 --override=colors-dark.background=$2 sh -c 'sleep 300']==])" > /dev/null 2>&1
  until_window "formalshell-shot-$1" 10
  "$wmctl_bin" dispatch "hl.dsp.window.float({ $sel, action = 'enable' })" > /dev/null 2>&1
  "$wmctl_bin" dispatch "hl.dsp.window.resize({ x = $5, y = $6, $sel })" > /dev/null 2>&1
  "$wmctl_bin" dispatch "hl.dsp.window.move({ x = $3, y = $4, $sel })" > /dev/null 2>&1
  "$wmctl_bin" dispatch "hl.dsp.focus({ $sel })" > /dev/null 2>&1
  sleep 0.5
}
# shoot <name> <x> <y>: the overlay, a click at (x, y), the status after.
shoot() {
  call screenshot open "" > /dev/null 2>&1
  ready
  vp at "$2" "$3" "$LW" "$LH"
  sleep 0.5
  call screenshot status > "$d/$1-hover.json" 2>&1
  press "$2" "$3"
  settled "$1"
  "$wmctl_bin" -j clients > "$d/$1-clients.json" 2>&1
}

win a c03030 200 200 600 400
win b 1f6feb 500 250 500 300
"$wmctl_bin" -j monitors > "$d/monitors.json" 2>&1
"$grim_bin" "$d/capture-window-scene.png"
shoot shadow 300 400
settings_retarget '.screenshot.windowShadow = false'
until_jq 10 "$d/retargeted.json" '.output.windowShadow == false' call screenshot status
shoot bare 300 400
win c 30a040 $(( LW - 200 )) 300 500 300
shoot off $(( LW - 100 )) 450
call debug windowFrames false > /dev/null 2>&1
shoot crop 300 400
call debug windowFrames true > /dev/null 2>&1
EOS
  } | write_script "$script"
  wm_exec_once "bash $script"
}

leg_capture_window_assert() {
  local d="$capture_window_dir" s f gw gh ww wh p rgb a
  s=$("$jq_bin" -r '.[0].scale' "$d/monitors.json")
  dims() { "$file_bin" -b "$1" | sed -n 's/.*PNG image data, \([0-9]*\) x \([0-9]*\).*/\1 \2/p'; }
  px() { awk -v s="$s" -v n="$1" 'BEGIN { printf "%d", n * s + 0.5 }'; }
  near() { [ $(( $1 - $2 )) -le 2 ] && [ $(( $2 - $1 )) -le 2 ]; }
  alpha() { "$convert_bin" "$1" -crop "1x1+$2+$3" +repage -format '%[fx:int(a*255+0.5)]' info: 2>/dev/null; }
  # tone <r g b>: which of red, green and blue a pixel is, or `none`.
  tone() { awk '{ if ($1 > 150 && $2 < 110 && $3 < 110) print "red"; else if ($3 > 180 && $1 < 110) print "blue"; else if ($2 > 130 && $1 < 110 && $3 < 110) print "green"; else print "none" }' <<< "$1"; }
  shot() {
    expect_jq "$d/$1.json" '.capturing == false and .lastError == "" and .lastCancelled == false' "--capture-window: the $1 shot did not settle clean"
    f=$("$jq_bin" -r '.lastPath' "$d/$1.json")
    [ -f "$f" ] || fail "--capture-window: the $1 shot left no file at '$f'"
    expect_jq "$d/$1-hover.json" '.overlay.selectionKind == "window"' "--capture-window: the $1 click was not over a window"
    read -r gw gh <<< "$(dims "$f")"
    echo "SMOKE_CAPTURE_WINDOW_${1^^} $f"
  }

  echo "SMOKE_CAPTURE_WINDOW_SCENE $d/capture-window-scene.png"
  # Shadow on: the frame on its margin.
  shot shadow
  expect_jq "$d/shadow.json" '.lastWindow == "frame"' "--capture-window: the shadow shot did not take the window's frame"
  ww=$(px 600); wh=$(px 400)
  p=$(( (gw - ww) / 2 ))
  [ "$p" -gt 8 ] && near "$gh" $(( wh + 2 * p )) || fail "--capture-window: the shadowed frame is ${gw}x${gh}, the window ${ww}x${wh} with no even margin round it"
  a=$(alpha "$f" 1 1)
  [ "$a" = 0 ] || fail "--capture-window: the shadow's corner is not clear (alpha $a)"
  a=$(alpha "$f" $(( gw / 2 )) $(( p + wh + p / 4 )))
  [ "$a" -ge 12 ] || fail "--capture-window: the band under the window carries no cast (alpha $a)"
  rgb=$(pixel "$f" $(( p + $(px 450) )) $(( p + $(px 150) )))
  [ "$(tone "$rgb")" = red ] || fail "--capture-window: A's covered part in the shadowed frame is '$rgb', not A's red"
  echo "capture-window: shadow (${gw}x${gh}, margin $p, band alpha $a)"

  # Shadow off: the bare frame, covered and off the output.
  shot bare
  expect_jq "$d/bare.json" '.lastWindow == "frame" and .output.windowShadow == false' "--capture-window: the bare shot did not take the window's frame"
  near "$gw" "$ww" && near "$gh" "$wh" || fail "--capture-window: the bare frame is ${gw}x${gh}, the window ${ww}x${wh}"
  rgb=$(pixel "$f" "$(px 450)" "$(px 150)")
  [ "$(tone "$rgb")" = red ] || fail "--capture-window: A's covered part is '$rgb', not A's red"
  echo "capture-window: bare (${gw}x${gh}, covered part $rgb)"
  shot off
  expect_jq "$d/off.json" '.lastWindow == "frame"' "--capture-window: the off-output shot did not take the window's frame"
  read -r ww wh <<< "$("$jq_bin" -r '.[] | select(.class == "formalshell-shot-c") | "\(.size[0]) \(.size[1])"' "$d/off-clients.json")"
  "$jq_bin" -e --argjson lw "$("$jq_bin" -r '.[0].width / .[0].scale' "$d/monitors.json")" '.[] | select(.class == "formalshell-shot-c") | .at[0] + .size[0] > $lw' "$d/off-clients.json" > /dev/null \
    || fail "--capture-window: C was not left hanging off the output"
  near "$gw" "$(px "$ww")" && near "$gh" "$(px "$wh")" || fail "--capture-window: C came out ${gw}x${gh}, the window $(px "$ww")x$(px "$wh")"
  rgb=$(pixel "$f" "$(px 450)" "$(px 150)")
  [ "$(tone "$rgb")" = green ] || fail "--capture-window: C's part past the output is '$rgb', not C's green"
  echo "capture-window: off (${gw}x${gh}, off-output part $rgb)"

  # No frame offered: the crop.
  shot crop
  expect_jq "$d/crop.json" '.lastWindow == "crop"' "--capture-window: with no frame offered the shot did not fall back to the crop"
  near "$gw" "$(px 600)" && near "$gh" "$(px 400)" || fail "--capture-window: the crop is ${gw}x${gh}, A's box $(px 600)x$(px 400)"
  rgb=$(pixel "$f" "$(px 450)" "$(px 150)")
  [ "$(tone "$rgb")" = blue ] || fail "--capture-window: the crop's covered part is '$rgb', not B's blue over it"
  echo "capture-window: crop (${gw}x${gh}, covered part $rgb)"
}
