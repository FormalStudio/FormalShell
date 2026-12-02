# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture drives the capture overlay (docs/superpowers/specs/2026-12-02-capture.md
# §1) on a real pointer (dev/vpointer.py) and real keys (wtype), over the
# base run's fixture window and a second foot beside it, with
# `screenshot status` only read. Each pass opens it with `screenshot open ""`
# the way the Print bind does:
#
# - a drag from the bar's corner into the window: the file the drag's size
#   at the output's scale, and the same pixels as a frame grim took of the
#   screen before the overlay opened (the crop comes off the freeze);
# - a click on the fixture window: its box (`screenshot.windowShadow` off,
#   the frame bare); a click on the bar's strip, where no window is: the
#   whole output, at the monitor's own size;
# - the wheel walking the windows top first under the stale audit, the
#   focused one first, holding at the end, and a move back over a window
#   leaving the walk; Escape cancelling with no file;
# - the 1, 2 and 3 keys and a click on the Screen segment narrowing the
#   scope, a parked pointer raising the toolbar's tooltip layer, the Timer
#   menu opened by a click, Escape closing the menu before the overlay, and
#   a right click cancelling;
# - Timer at 3 picked off its menu by a click and kept in state.json, a
#   desktop click unmapping the overlay for the countdown chip's own
#   input-transparent layer, and the live grim taken once it is gone: the
#   file matches the reference frame, chip and overlay absent;
# - `screenshot annotate ""`: a drag held with its handles, the bottom-right
#   handle dragged out, the region moved by a drag inside it, Return
#   taking it at its new size, Annotate not written to state.json;
# - R toggling Record (the line turns `destructive`), a desktop click
#   starting the recorder on the output, the overlay opened again during
#   the recording with Record checked, and R stopping it.
#
# Every frame is pulled for reading: the overlay with a window hovered, its
# tooltip, the open menu, the countdown, the held region, Record on.
leg_capture_flag="--capture"
leg_capture_order=200
leg_capture_compositors="hyprland shoji"
leg_capture_claims="recording.noDmabuf=true screen=shared"
leg_capture_needs="file jq foot wtype wlrctl python3 convert"
leg_capture_fixture_window=keep

leg_capture_fixture() {
  # Software rendering has no GPU buffer for wf-recorder to import.
  settings_pin '.screenshot.windowShadow = false'
  if ! leg_on record; then
    settings_pin '.recording.noDmabuf = true'
  fi
}

capture_vpointer="$PWD/dev/vpointer.py"
capture_dir="$shot_dir/capture"
capture_frames=(capture-overlay capture-tooltip capture-menu capture-countdown capture-annotate capture-record)

leg_capture_timing() {
  leg_timing 150
}

leg_capture_drive() {
  local script="$shot_dir/capture-drive.sh"
  mkdir -p "$capture_dir"
  {
    printf 'vpointer=%q\nd=%q\nstate=%q\n' "$capture_vpointer" "$capture_dir" "$iso_home/.local/state/formalshell/state.json"
    printf 'stale_start() { %s; }\nstale_stop() { %s; }\n' "$(stale_audit_start)" "$(stale_audit_stop capture-walk)"
    cat <<'EOS'
vp() { "$python3_bin" "$vpointer" "$@" > /dev/null 2>&1; }
read -r LW LH <<< "$("$wmctl_bin" -j monitors | "$jq_bin" -r '.[0] | "\((.width / .scale) | round) \((.height / .scale) | round)"')"
to() { vp at "$1" "$2" "$LW" "$LH"; sleep 0.15; }
press() { vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 40 up; sleep 0.4; }
# drag x0 y0 x1 y1: the button held from one point to the other in steps,
# on one virtual pointer, which lets its button go when it is destroyed.
drag() {
  local i steps=()
  for i in 1 2 3 4 5 6; do steps+=(at $(( $1 + ($3 - $1) * i / 6 )) $(( $2 + ($4 - $2) * i / 6 )) "$LW" "$LH" wait 30); done
  vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 60 "${steps[@]}" wait 60 up
  sleep 0.5
}
key() { "$wtype_bin" -k "$1"; sleep 0.4; }
st() { call screenshot status > "$d/$1.json" 2>&1; }
ready() { until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status; sleep 0.3; }
settled() { until_jq 20 "$d/$1.json" '.capturing == false and .recording == false' call screenshot status; }
centre() { "$jq_bin" -r --arg b "$1" '.overlay.buttons[$b] | "\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"' "$d/$2.json"; }
button() { local x y; read -r x y <<< "$(centre "$1" "$2")"; press "$x" "$y"; }

"$wmctl_bin" -j monitors > "$d/monitors.json" 2>&1
"$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot_bin --app-id=formalshell-capture-b sh -c 'sleep 300']==])" > /dev/null 2>&1
until_window formalshell-capture-b 10
sleep 1.5
"$wmctl_bin" -j clients > "$d/clients.json" 2>&1
to 4 4
"$grim_bin" "$d/reference.png"

# A drag from the bar's corner into the window.
call screenshot open "" > "$d/drag-reply.txt" 2>&1
ready
drag 20 10 420 310
settled drag

# A click on the fixture window, then on the bar's strip.
read -r wx wy <<< "$("$jq_bin" -r '[.[] | select(.class != "formalshell-capture-b")][0] | "\(.at[0] + .size[0] / 2 | floor) \(.at[1] + .size[1] / 2 | floor)"' "$d/clients.json")"
call screenshot open "" > /dev/null 2>&1
ready
to "$wx" "$wy"
sleep 0.6
st hover
"$grim_bin" "$d/capture-overlay.png"
press "$wx" "$wy"
settled window
call screenshot open "" > /dev/null 2>&1
ready
press $(( LW / 2 )) 3
settled desktop

# The wheel over the windows, and Escape.
call screenshot open "" > /dev/null 2>&1
ready
to "$wx" "$wy"
stale_start
for n in 1 2 3 4; do vp notch 1; sleep 0.4; st "walk-$n"; done
vp notch -1
sleep 0.4
st walk-back
stale_stop
to $(( wx + 40 )) $(( wy + 40 ))
sleep 0.3
st walk-left
key Escape
st escaped

# The segments by key and by click, a tooltip, the Timer menu, and the
# cancel paths.
call screenshot open "" > /dev/null 2>&1
ready
to "$wx" "$wy"
key 1
st scope-1
key 3
st scope-3
key 2
st scope-2
button screen scope-2
st scope-click
read -r ax ay <<< "$(centre annotate scope-click)"
to "$ax" "$ay"
sleep 0.9
"$wmctl_bin" -j layers > "$d/tooltip-layers.json" 2>&1
"$grim_bin" "$d/capture-tooltip.png"
button timer scope-click
st menu
"$grim_bin" "$d/capture-menu.png"
key Escape
st menu-closed
key Escape
st menu-escaped
call screenshot open "" > /dev/null 2>&1
ready
to 600 400
"$wlrctl_bin" pointer click right > /dev/null 2>&1
sleep 0.5
st right-click

# Timer at 3 off its menu, and a desktop click, against a frame taken with
# the pointer where the click leaves it.
to $(( LW / 2 )) 3
sleep 0.5
"$grim_bin" "$d/reference-timer.png"
call screenshot open "" > /dev/null 2>&1
ready
st timer-open
button timer timer-open
st timer-menu
button timer-3 timer-menu
st timer-set
cp "$state" "$d/timer-state.json" 2>/dev/null
press $(( LW / 2 )) 3
sleep 1
st counting
"$wmctl_bin" -j layers > "$d/countdown-layers.json" 2>&1
"$grim_bin" "$d/capture-countdown.png"
settled timer
call screenshot open "" > /dev/null 2>&1
ready
call screenshot tool timer-0 > /dev/null 2>&1
key Escape

# Annotate: held, resized, moved, taken.
call screenshot annotate "" > /dev/null 2>&1
ready
drag 100 150 400 350
st held
drag 400 350 460 400
st resized
drag 200 220 250 250
st moved
"$grim_bin" "$d/capture-annotate.png"
key Return
settled annotated
cp "$state" "$d/annotate-state.json" 2>/dev/null

# Record: on, a recording of the output, stopped from the overlay.
call screenshot open "" > /dev/null 2>&1
ready
to "$wx" "$wy"
key r
st record-on
"$grim_bin" "$d/capture-record.png"
press $(( LW / 2 )) 3
until_jq 10 "$d/recording.json" '.recording == true' call screenshot status
sleep 2
call screenshot open "" > /dev/null 2>&1
ready
st record-again
key r
sleep 0.5
st record-stopped
until_jq 25 "$d/record-settled.json" '.recording == false' call screenshot status
call record status > "$d/record-status.json" 2>&1
EOS
  } | write_script "$script"
  wm_exec_once "bash $script"
}

leg_capture_assert() {
  local d="$capture_dir" s="${out_scale:-1}" f mw mh dims want got name
  for f in drag window desktop hover walk-1 walk-4 escaped scope-1 scope-click menu menu-closed menu-escaped right-click timer-set counting timer held resized moved annotated record-on record-again; do
    [ -s "$d/$f.json" ] || fail "capture: no status at $d/$f.json"
  done
  png_dims() { "$file_bin" -b "$1" | sed -n 's/.*PNG image data, \([0-9]*\) x \([0-9]*\).*/\1 \2/p'; }
  near() { [ $(( $1 - $2 )) -le 1 ] && [ $(( $2 - $1 )) -le 1 ]; }
  shot() {
    local path
    path=$("$jq_bin" -r '.lastPath // empty' "$d/$1.json")
    expect_jq "$d/$1.json" '.capturing == false and .lastError == "" and .lastCancelled == false' "capture: the $1 shot did not settle clean"
    [ -f "$path" ] || fail "capture: the $1 shot left no file at '$path'"
    "$file_bin" "$path" | grep -q "PNG image data" || fail "capture: the $1 shot is not a PNG: $("$file_bin" -b "$path")"
    echo "$path"
  }
  # logical <n>: a logical length at the output's scale, rounded.
  logical() { awk -v s="$s" -v n="$1" 'BEGIN { printf "%d", n * s + 0.5 }'; }

  # The drag: its size, and the reference frame's pixels.
  f=$(shot drag)
  read -r gw gh <<< "$(png_dims "$f")"
  near "$gw" "$(logical 400)" && near "$gh" "$(logical 300)" || fail "capture: a 400x300 drag at scale $s came out ${gw}x${gh}"
  local x0 y0 ref_px got_px
  x0=$(logical 20); y0=$(logical 10)
  "$convert_bin" "$d/reference.png" -crop "${gw}x${gh}+${x0}+${y0}" +repage "$d/reference-drag.png"
  got=$(diff_px "$d/reference-drag.png" "$f" 8)
  [ "$got" -le $(( gw * gh / 100 )) ] || fail "capture: the drag's file differs from the screen under it in $got of $((gw * gh)) pixels"
  ref_px=$(pixel "$d/reference.png" $(( x0 + 30 )) $(( y0 + 30 )))
  got_px=$(pixel "$f" 30 30)
  [ "$ref_px" = "$got_px" ] || fail "capture: the drag's pixel (30,30) is '$got_px', the screen's under it '$ref_px'"
  echo "SMOKE_CAPTURE_DRAG $f (${gw}x${gh}, $got pixels off the reference, pixel $got_px)"

  # The window click and the desktop click.
  expect_jq "$d/hover.json" '.overlay.selectionKind == "window" and .overlay.selectionLabel != "" and .overlay.drawableWindows >= 2 and .overlay.namedWindows == 0' "capture: hovering the window did not select it"
  want=$("$jq_bin" -r '.overlay.selection | "\(.width) \(.height)"' "$d/hover.json")
  read -r ww wh <<< "$want"
  f=$(shot window)
  read -r gw gh <<< "$(png_dims "$f")"
  near "$gw" "$(logical "${ww%.*}")" && near "$gh" "$(logical "${wh%.*}")" || fail "capture: the window click (${ww}x${wh} logical) came out ${gw}x${gh}"
  echo "SMOKE_CAPTURE_WINDOW $f (${gw}x${gh})"
  read -r mw mh <<< "$("$jq_bin" -r '.[0] | "\(.width) \(.height)"' "$d/monitors.json")"
  f=$(shot desktop)
  read -r gw gh <<< "$(png_dims "$f")"
  [ "$gw $gh" = "$mw $mh" ] || fail "capture: the desktop click came out ${gw}x${gh}, the output is ${mw}x${mh}"
  echo "SMOKE_CAPTURE_DESKTOP $f (${gw}x${gh}, the output)"

  # The wheel: focused first, then down the stack, holding at the end.
  local labels
  labels=$(for n in 1 2 3 4; do "$jq_bin" -r '"\(.overlay.walk) \(.overlay.selectionLabel)"' "$d/walk-$n.json"; done)
  echo "$labels"
  expect_jq "$d/walk-1.json" '.overlay.walk == 0 and .overlay.selectionKind == "window"' "capture: the first notch did not land on the top window"
  expect_jq "$d/walk-2.json" '.overlay.walk == 1' "capture: the second notch did not walk down"
  "$jq_bin" -e --slurpfile a "$d/walk-1.json" '.overlay.selectionLabel != $a[0].overlay.selectionLabel' "$d/walk-2.json" > /dev/null || fail "capture: the walk's second window is its first"
  expect_jq "$d/walk-4.json" '.overlay.walk == 1' "capture: the walk wrapped or ran past the last window"
  expect_jq "$d/walk-back.json" '.overlay.walk == 0' "capture: a notch up did not walk back"
  expect_jq "$d/walk-left.json" '.overlay.walk == null' "capture: moving off the walk's place kept walking"
  stale_audit_assert capture-walk
  expect_jq "$d/escaped.json" '.overlay.open == false and .lastCancelled == true and .capturing == false' "capture: Escape did not cancel"

  # The segments, the tooltip, the menu and the cancel paths.
  expect_jq "$d/scope-1.json" '.overlay.scope == "screen" and .overlay.selectionKind == "output"' "capture: 1 did not pick Screen"
  expect_jq "$d/scope-3.json" '.overlay.scope == "window"' "capture: 3 did not pick Window"
  expect_jq "$d/scope-2.json" '.overlay.scope == "selection"' "capture: 2 did not pick Selection"
  expect_jq "$d/scope-click.json" '.overlay.scope == "screen"' "capture: a click on the Screen segment did not pick it"
  "$jq_bin" -e "$layers_jq"'layer("formalshell:tooltip") | length == 1' "$d/tooltip-layers.json" > /dev/null || fail "capture: no tooltip over a parked toolbar button"
  expect_jq "$d/menu.json" '.overlay.menu == "timer" and (.overlay.buttons | has("timer-5"))' "capture: a click on Timer did not open its menu"
  expect_jq "$d/menu-closed.json" '.overlay.open == true and .overlay.menu == ""' "capture: Escape did not close the menu first"
  expect_jq "$d/menu-escaped.json" '.overlay.open == false' "capture: the second Escape did not cancel"
  expect_jq "$d/right-click.json" '.overlay.open == false and .lastCancelled == true' "capture: a right click did not cancel"

  # The timer: kept, counted on its own layer, and the live shot clean.
  expect_jq "$d/timer-set.json" '.overlay.timer == 3 and .overlay.menu == ""' "capture: the menu's 3 seconds row did not set the timer"
  expect_jq "$d/timer-state.json" '.capture.timer == 3' "capture: the timer was not kept in state.json"
  expect_jq "$d/counting.json" '.overlay.open == false and .overlay.countdown != null and .capturing == true' "capture: no countdown after the desktop click"
  "$jq_bin" -e "$layers_jq"'(layer("formalshell:capture-countdown") | length == 1) and (layer("formalshell:capture") | length == 0)' "$d/countdown-layers.json" > /dev/null \
    || fail "capture: the countdown did not replace the overlay with its own layer"
  f=$(shot timer)
  read -r gw gh <<< "$(png_dims "$f")"
  [ "$gw $gh" = "$mw $mh" ] || fail "capture: the timed shot came out ${gw}x${gh}, the output is ${mw}x${mh}"
  got=$(diff_px "$d/reference-timer.png" "$f" 8 "$(logical 400)x$(logical 120)+$(( mw / 2 - $(logical 200) ))+$(( mh - $(logical 120) ))")
  [ "$got" -le 400 ] || fail "capture: the timed shot's bottom centre differs from the screen in $got pixels: the chip or the toolbar was photographed"
  echo "SMOKE_CAPTURE_TIMER $f ($got pixels off the reference where the chip stood)"

  # Annotate.
  expect_jq "$d/held.json" '.overlay.stage == "held" and .overlay.handles == true and .overlay.selection.width == 300 and .overlay.selection.height == 200' "capture: Annotate did not hold the drag"
  expect_jq "$d/resized.json" '.overlay.selection.width == 360 and .overlay.selection.height == 250 and .overlay.selection.x == 100' "capture: the bottom-right handle did not resize the region"
  expect_jq "$d/moved.json" '.overlay.selection.x == 150 and .overlay.selection.y == 180 and .overlay.selection.width == 360' "capture: a drag inside did not move the region"
  f=$(shot annotated)
  read -r gw gh <<< "$(png_dims "$f")"
  near "$gw" "$(logical 360)" && near "$gh" "$(logical 250)" || fail "capture: the held region came out ${gw}x${gh}"
  expect_jq "$d/annotate-state.json" '.capture.annotate == false' "capture: annotate() wrote Annotate into state.json"
  echo "SMOKE_CAPTURE_ANNOTATE $f (${gw}x${gh})"

  # Record.
  expect_jq "$d/record-on.json" '.overlay.record == true' "capture: R did not turn Record on"
  expect_jq "$d/recording.json" '.recording == true' "capture: the desktop click with Record on started no recording"
  expect_jq "$d/record-again.json" '.overlay.record == true and .recording == true' "capture: the overlay opened during a recording did not show Record checked"
  expect_jq "$d/record-stopped.json" '.overlay.open == false' "capture: R during a recording left the overlay up"
  expect_jq "$d/record-settled.json" '.recording == false' "capture: R did not stop the recording"
  cat "$d/record-status.json"; echo

  for name in "${capture_frames[@]}"; do
    [ -s "$d/$name.png" ] || fail "capture: no $name frame"
    n=${name#capture-}; echo "SMOKE_CAPTURE_FRAME_${n^^} $d/$name.png"
  done
}
