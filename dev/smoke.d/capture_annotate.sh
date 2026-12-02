# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture-annotate drives the screenshot editor
# (docs/superpowers/specs/2026-12-02-capture.md §2) with a real pointer
# (dev/vpointer.py, wlrctl) and real keys (wtype), `screenshot status`'s
# `editor` block only read, over a wallpaper flat grey on its top half and
# a 12px black and white checker on its bottom half:
#
# - in place: `screenshot annotate ""` and a drag held, the tools card
#   under the selection; every tool picked by its key and drawn (rect,
#   ellipse, arrow, line, pen, highlighter, two markers numbered 1 and 2,
#   a text box typed on real keys in white picked off the Q popover, a
#   mosaic and a spotlight over the checker); Z and X walking the history;
#   the region moved by a drag on bare picture under the stale audit and
#   resized by its bottom-right handle with every shape's box where it was;
#   Return through the output step. Off the exported PNG at each shape's
#   own pixels: the strawberry ink, the highlighter's multiplied red,
#   tesseract reading the text, the mosaic differing from the screen and
#   one colour a block, the spotlight darkening the grey outside it and
#   leaving the checker inside it, and the overlay's frame over the crop
#   the same pixels as the export;
# - a click on a window under `screenshot annotate ""` opening the editor
#   on the window's own frame (`where` `file`, `lastWindow` `frame`), Escape
#   cancelling the shot, and a second one's Return saving the frame on its
#   shadow's margin;
# - the editor on a file: a thumbnail click opening it, Ctrl+wheel zooming
#   about the pointer, Space+drag panning, Ctrl+0 fitting, a rect drawn and
#   Return writing the file back with the rect in it at its size; two more
#   files through `screenshot edit`, a rect undone (no ink in the file) and
#   one undone and redone (ink);
# - Copy text off a shot of a foot window carrying known text, the toolbar's
#   button clicked: the text on the clipboard;
# - the text layer over that shot (§9): Shift+T, a drag over EDITOR off
#   `textLayer.wordBoxes` selecting it, Ctrl+C putting it on the clipboard
#   with its toast, a double click taking TEXT and a triple click the whole
#   line as one band; the band lighting its own pixels and not a 6px ring
#   round them at fit and again zoomed and panned (each frame against one
#   with the selection cleared by Escape, the editor left open), and the
#   written shot carrying none of it. In place, the resized region's layer
#   reading the region's own crop;
# - state.json's `capture` keeping the colour, width and last tool.
#
# Every step is photographed: the editor with its shapes, the colour
# popover, the resized region, a word and a line selected, the line zoomed
# and panned, the editor on a file zoomed and panned.
leg_capture_annotate_flag="--capture-annotate"
leg_capture_annotate_order=207
leg_capture_annotate_compositors="hyprland"
leg_capture_annotate_needs="file jq foot wtype wlrctl python3 convert tesseract wl-copy wl-paste"
leg_capture_annotate_claims="pointer clipboard screen=shared"

capture_annotate_dir="$shot_dir/capture-annotate"

leg_capture_annotate_timing() {
  leg_timing 175
}

leg_capture_annotate_drive() {
  local script="$shot_dir/capture-annotate-drive.sh"
  mkdir -p "$capture_annotate_dir"
  {
    printf 'vpointer=%q\nd=%q\nstate=%q\n' "$PWD/dev/vpointer.py" "$capture_annotate_dir" "$iso_home/.local/state/formalshell/state.json"
    printf 'stale_start() { %s; }\nstale_stop() { %s; }\n' "$(stale_audit_start)" "$(stale_audit_stop capture-annotate-move)"
    cat <<'EOS'
vp() { "$python3_bin" "$vpointer" "$@" > /dev/null 2>&1; }
read -r LW LH <<< "$("$wmctl_bin" -j monitors | "$jq_bin" -r '.[0] | "\((.width / .scale) | round) \((.height / .scale) | round)"')"
to() { vp at "$1" "$2" "$LW" "$LH"; sleep 0.15; }
press() { vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 40 up; sleep 0.4; }
# drag x0 y0 x1 y1 [wiggle]: the button held from one point to the other in
# eight steps, every other one <wiggle> off the line.
drag() {
  local i steps=() off
  for i in 1 2 3 4 5 6 7 8; do
    off=$(( i % 2 * ${5:-0} ))
    steps+=(at $(( $1 + ($3 - $1) * i / 8 )) $(( $2 + ($4 - $2) * i / 8 + (i < 8 ? off : 0) )) "$LW" "$LH" wait 30)
  done
  vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 60 "${steps[@]}" wait 60 up
  sleep 0.4
}
key() { "$wtype_bin" "$@"; sleep 0.35; }
st() { call screenshot status > "$d/$1.json" 2>&1; }
editor() { until_jq "${3:-10}" "$d/$1.json" "$2" call screenshot status; }
button() {
  local x y
  read -r x y <<< "$("$jq_bin" -r --arg b "$1" '.editor.buttons[$b] | "\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"' "$d/$2.json")"
  press "$x" "$y"
}
sha() { sha256sum "$1" 2>/dev/null | cut -d' ' -f1; }
# rewritten <path> <sha>: until the file's sum moves off <sha>, 15s at most.
rewritten() {
  for _ in $(seq 1 30); do [ "$(sha "$1")" != "$2" ] && [ -s "$1" ] && return 0; sleep 0.5; done
  return 1
}

"$convert_bin" -size "${out_w}x$(( out_h / 2 ))" xc:'#9a9a9a' \
  \( -size 2x2 xc:white -fill black -draw 'point 0,0' -draw 'point 1,1' -filter point -resize 24x24 -write mpr:tile +delete -size "${out_w}x$(( out_h - out_h / 2 ))" tile:mpr:tile \) \
  -append "$d/wall.png"
call wallpaper set "$d/wall.png" > /dev/null 2>&1
until_wallpaper "$d/wall.png"
until_settled
to 4 4
"$grim_bin" "$d/bare.png"

# The selection and its cells: three rows of four, the third on the checker.
x0=$(( LW / 10 )); x1=$(( LW * 9 / 10 )); y0=$(( LH * 12 / 100 )); y1=$(( LH * 82 / 100 ))
cw=$(( (x1 - x0 - 80) / 4 ))
col() { echo $(( x0 + 40 + cw * $1 )); }
r1=$(( LH * 18 / 100 )); r1b=$(( LH * 30 / 100 ))
r2=$(( LH * 36 / 100 )); r2m=$(( LH * 40 / 100 ))
r3=$(( LH * 56 / 100 )); r3b=$(( LH * 76 / 100 ))

call screenshot annotate "" > /dev/null 2>&1
until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status
sleep 0.3
drag "$x0" "$y0" "$x1" "$y1"
editor held '.editor.open and .editor.where == "place" and .overlay.handles'
"$grim_bin" "$d/place-empty.png"

key -k r; drag "$(col 0)" "$r1" $(( $(col 1) - 30 )) "$r1b"
key -k e; drag "$(col 1)" "$r1" $(( $(col 2) - 30 )) "$r1b"
key -k a; drag "$(col 2)" "$r1b" $(( $(col 3) - 30 )) "$r1"
key -k w; drag "$(col 3)" "$r1" $(( $(col 4) - 30 )) "$r1b"
key -k d; drag "$(col 0)" "$r2m" $(( $(col 1) - 30 )) "$r2m"
key -k h; drag "$(col 1)" "$r2m" $(( $(col 2) - 30 )) "$r2m"
key -k b; press $(( $(col 2) + 30 )) "$r2m"; press $(( $(col 2) + cw / 2 + 20 )) "$r2m"
key -k g; drag "$(col 0)" "$r3" $(( $(col 2) - 30 )) "$r3b"
key -M shift -k b -m shift; drag $(( $(col 2) + 20 )) "$r3" $(( $(col 4) - 40 )) "$r3b"
st drawn

# The text box, white off the colour popover.
key -k q
editor popover '.editor.popover == "color"' 5
"$grim_bin" "$d/place-popover.png"
button color-white popover
key -k t
press "$(col 3)" "$r2"
editor typing '.editor.text != null' 5
key HELLO
key -k Escape
editor shapes '.editor.text == null and (.editor.shapes | length) == 11'
"$grim_bin" "$d/place-shapes.png"

# The history.
key -k z
st undone
key -k x
st redone

# The region moved and back on bare picture, under the stale audit.
key -k v
st before-move
stale_start
drag $(( x0 + 40 )) $(( y0 + 20 )) $(( x0 + 70 )) $(( y0 + 40 ))
st moved
drag $(( x0 + 70 )) $(( y0 + 40 )) $(( x0 + 40 )) $(( y0 + 20 ))
sleep 0.4
stale_stop
st moved-back
# Nothing is selected now, so the swatch recolours no shape.
call screenshot tool color-strawberry > /dev/null 2>&1

# The bottom-right handle out.
drag "$x1" "$y1" $(( x1 + 30 )) $(( y1 + 20 ))
st resized
"$grim_bin" "$d/place-resized.png"
key -k Return
until_jq 20 "$d/exported.json" '.capturing == false and .editor.open == false and .lastPath != ""' call screenshot status

# A window opens the editor on its own frame.
"$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot_bin --app-id=formalshell-annotate-ocr --font=monospace:size=28 sh -c 'printf \"FORMALSHELL EDITOR TEXT\\n\"; sleep 300']==])" > /dev/null 2>&1
until_window formalshell-annotate-ocr 10
sleep 1.5
"$wmctl_bin" -j clients > "$d/clients.json" 2>&1
read -r wx wy <<< "$("$jq_bin" -r '[.[] | select(.class == "formalshell-annotate-ocr")][0] | "\(.at[0] + .size[0] / 2 | floor) \(.at[1] + .size[1] / 2 | floor)"' "$d/clients.json")"
call screenshot annotate "" > /dev/null 2>&1
until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status
sleep 0.3
to "$wx" "$wy"
press "$wx" "$wy"
editor window '.editor.open and .editor.where == "file"'
"$grim_bin" "$d/place-window.png"
key -k Escape
editor window-closed '.editor.open == false and .overlay.open == false and .capturing == false'
call screenshot annotate "" > /dev/null 2>&1
until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status
sleep 0.3
to "$wx" "$wy"
press "$wx" "$wy"
editor window-again '.editor.open and .editor.where == "file"'
key -k Return
editor window-saved '.editor.open == false and .capturing == false and .lastPath != ""' 20

# Copy text off a shot of the window.
"$wl_copy_bin" 'before copy text'
call screenshot full > /dev/null 2>&1
until_jq 15 "$d/ocr-shot.json" '.capturing == false and .lastPath != ""' call screenshot status
cp "$("$jq_bin" -r .lastPath "$d/ocr-shot.json")" "$d/ocr-shot.png"
call screenshot edit "" > "$d/ocr-edit-reply.txt" 2>&1
editor ocr-open '.editor.open and .editor.where == "file"'
sleep 0.5
st ocr-open
button ocr ocr-open
for _ in $(seq 1 40); do
  "$wl_paste_bin" --no-newline > "$d/ocr-clipboard.txt" 2>/dev/null
  grep -q FORMALSHELL "$d/ocr-clipboard.txt" && break
  sleep 0.5
done
call capture status > "$d/ocr-capture.json" 2>&1
st ocr-read

# The text layer over the same shot: a word dragged, copied, a double and a
# triple click, the line's highlight zoomed and panned, Escape clearing it.
editor text-ready '.editor.textLayer.state == "ready"' 30
"$wl_copy_bin" 'before text layer'
key -M shift -k t -m shift
st text-tool
"$grim_bin" "$d/text-none.png"
# word <status> <text> <frac>: the point <frac> of the way across the word's
# box, on its middle row, in logical pixels.
word() { "$jq_bin" -r --arg w "$2" --argjson f "$3" '.editor as $e | [$e.textLayer.wordBoxes[] | select(.text == $w)][0] | "\($e.view.x + (.x + .width * $f) * $e.view.scale | floor) \($e.view.y + (.y + .height / 2) * $e.view.scale | floor)"' "$d/$1.json"; }
read -r ax ay <<< "$(word text-tool EDITOR 0.1)"
read -r bx by <<< "$(word text-tool EDITOR 0.9)"
drag "$ax" "$ay" "$bx" "$by"
st text-word
"$grim_bin" "$d/text-word.png"
key -M ctrl -k c -m ctrl
for _ in $(seq 1 20); do
  "$wl_paste_bin" --no-newline > "$d/text-clipboard.txt" 2>/dev/null
  [ "$(cat "$d/text-clipboard.txt")" = EDITOR ] && break
  sleep 0.25
done
call debug dump | "$jq_bin" '[.toasts[] | {summary, body}]' > "$d/text-toasts.json" 2>&1
read -r x y <<< "$(word text-tool TEXT 0.5)"
vp at "$x" "$y" "$LW" "$LH" wait 80 down wait 30 up wait 90 down wait 30 up; sleep 0.4
st text-double
read -r x y <<< "$(word text-tool FORMALSHELL 0.5)"
vp at "$x" "$y" "$LW" "$LH" wait 80 down wait 30 up wait 90 down wait 30 up wait 90 down wait 30 up; sleep 0.4
st text-triple
"$grim_bin" "$d/text-line.png"
to "$x" "$y"
"$wtype_bin" -M ctrl -s 1500 -m ctrl &
sleep 0.6
"$wlrctl_bin" pointer scroll -30 0 > /dev/null 2>&1
wait
sleep 0.4
st text-zoom
"$wtype_bin" -P space -s 2000 -p space &
sleep 0.6
drag "$x" $(( y + 40 )) $(( x + 80 )) $(( y + 80 ))
wait
st text-pan
"$grim_bin" "$d/text-pan.png"
key -k Escape
st text-escaped
"$grim_bin" "$d/text-pan-none.png"
key -M ctrl -k 0 -m ctrl
ocr=$("$jq_bin" -r .lastPath "$d/ocr-shot.json")
cp "$ocr" "$d/text-before.png"
before=$(sha "$ocr")
key -k Return
rewritten "$ocr" "$before"
editor ocr-closed '.editor.open == false' 15
cp "$ocr" "$d/text-export.png"
"$wmctl_bin" dispatch 'hl.dsp.window.close({ window = "class:formalshell-annotate-ocr" })' > /dev/null 2>&1
sleep 1

# The editor on a file, opened off the thumbnail.
call screenshot full > /dev/null 2>&1
until_jq 15 "$d/file-shot.json" '.capturing == false and .thumbnail.shown and .thumbnail.mapped and (.thumbnail.swipe.x | length) < 0.5' call screenshot status
f=$("$jq_bin" -r .lastPath "$d/file-shot.json")
cp "$f" "$d/undo.png"
cp "$f" "$d/redo.png"
cp "$f" "$d/file-before.png"
read -r tx ty < <("$jq_bin" -r '.thumbnail.rect | "\(.x + (.width / 2 | floor)) \(.y + (.height / 2 | floor))"' "$d/file-shot.json")
park "$tx" "$ty"
sleep 0.4
click
editor file-open '.editor.open and .editor.where == "file"'
sleep 0.5
st file-open
"$grim_bin" "$d/file-open.png"
read -r px py < <("$jq_bin" -r '.editor.viewport | "\(.x + (.width / 3 | floor)) \(.y + (.height / 3 | floor))"' "$d/file-open.json")
to "$px" "$py"
"$wtype_bin" -M ctrl -s 1500 -m ctrl &
sleep 0.6
"$wlrctl_bin" pointer scroll -30 0 > /dev/null 2>&1
wait
sleep 0.4
st file-zoom
"$grim_bin" "$d/file-zoom.png"
"$wtype_bin" -P space -s 2000 -p space &
sleep 0.6
drag "$px" "$py" $(( px + 80 )) $(( py + 40 ))
wait
st file-pan
"$grim_bin" "$d/file-pan.png"
key -M ctrl -k 0 -m ctrl
st file-fit
read -r ax ay bx by < <("$jq_bin" -r '.editor.viewport | "\(.x + (.width * 0.3 | floor)) \(.y + (.height * 0.3 | floor)) \(.x + (.width * 0.6 | floor)) \(.y + (.height * 0.6 | floor))"' "$d/file-fit.json")
key -k r
drag "$ax" "$ay" "$bx" "$by"
st file-shapes
"$grim_bin" "$d/file-shapes.png"
before=$(sha "$f")
key -k Return
rewritten "$f" "$before"
st file-done

# Undone, then undone and redone, each written back.
for pass in undo redo; do
  call screenshot edit "$d/$pass.png" > "$d/$pass-reply.txt" 2>&1
  editor "$pass-open" '.editor.open and .editor.where == "file"'
  sleep 0.5
  key -k r
  drag "$ax" "$ay" "$bx" "$by"
  st "$pass-drawn"
  key -k z
  [ "$pass" = undo ] || key -k x
  st "$pass-history"
  before=$(sha "$d/$pass.png")
  key -k Return
  rewritten "$d/$pass.png" "$before"
done
cp "$state" "$d/state.json" 2>/dev/null
EOS
  } | write_script "$script"
  wm_exec_once "bash $script"
}

# capture_annotate_ink <png> <x> <y>: the mean colour of the 3x3 patch about
# a point, as "r g b".
capture_annotate_ink() {
  patch_rgb "$1" "3x3+$(( $2 - 1 ))+$(( $3 - 1 ))"
}

leg_capture_annotate_assert() {
  local d=$capture_annotate_dir tag f e cx cy x y w h r g b block got ref mean_in mean_out area
  png_dims() { "$file_bin" -b "$1" | sed -n 's/.*PNG image data, \([0-9]*\) x \([0-9]*\).*/\1 \2/p'; }
  for f in bare place-empty place-popover place-shapes place-resized place-window ocr-shot text-word text-line text-pan file-open file-zoom file-pan file-shapes; do
    [ -s "$d/$f.png" ] || fail "--capture-annotate: no frame at $d/$f.png"
    tag=${f^^}
    echo "SMOKE_CAPTURE_ANNOTATE_${tag//-/_} $d/$f.png"
  done
  stale_audit_assert capture-annotate-move

  # In place.
  expect_jq "$d/held.json" '.editor.tool != null and .editor.shapes == []' "--capture-annotate: the editor did not open over the held drag" .editor
  "$jq_bin" -e '.editor.toolbar.y >= .overlay.selection.y + .overlay.selection.height - 2 or .editor.toolbar.y + .editor.toolbar.height <= .overlay.selection.y + .overlay.selection.height' "$d/held.json" > /dev/null \
    || fail "--capture-annotate: the tools card does not hug the selection's foot: $("$jq_bin" -c '{toolbar: .editor.toolbar, selection: .overlay.selection}' "$d/held.json")"
  expect_jq "$d/drawn.json" '[.editor.shapes[].kind] == ["rect", "ellipse", "arrow", "line", "pen", "highlighter", "marker", "marker", "mosaic", "spotlight"]' \
    "--capture-annotate: the tools drew the wrong shapes" '[.editor.shapes[].kind]'
  expect_jq "$d/drawn.json" '[.editor.shapes[] | select(.kind == "marker") | .number] == [1, 2]' "--capture-annotate: the markers are not numbered 1 and 2"
  expect_jq "$d/popover.json" '.editor.buttons["color-white"] != null and .editor.buttons["color-primary"] != null' "--capture-annotate: the colour popover lacks its swatches" '.editor.buttons | keys'
  expect_jq "$d/typing.json" '.editor.tool == "text"' "--capture-annotate: T did not pick the text tool" .editor.tool
  expect_jq "$d/shapes.json" 'any(.editor.shapes[]; .kind == "text" and .text == "HELLO" and .color == "#ffffff")' "--capture-annotate: the typed text box is not HELLO in white" '[.editor.shapes[] | select(.kind == "text")]'
  expect_jq "$d/undone.json" '(.editor.shapes | length) == 10 and .editor.redo == 1' "--capture-annotate: Z did not undo one shape" '{n: (.editor.shapes | length), undo: .editor.undo, redo: .editor.redo}'
  expect_jq "$d/redone.json" '(.editor.shapes | length) == 11 and .editor.redo == 0' "--capture-annotate: X did not redo it" '{n: (.editor.shapes | length), undo: .editor.undo, redo: .editor.redo}'
  expect_jq "$d/moved-back.json" '.editor.selected == null' "--capture-annotate: a press on bare picture left a shape selected" .editor.selected
  "$jq_bin" -e --slurpfile a "$d/before-move.json" '.overlay.selection.x - $a[0].overlay.selection.x == 30 and .overlay.selection.width == $a[0].overlay.selection.width' "$d/moved.json" > /dev/null \
    || fail "--capture-annotate: a drag on bare picture did not move the region 30 right: $("$jq_bin" -c .overlay.selection "$d/before-move.json") then $("$jq_bin" -c .overlay.selection "$d/moved.json")"
  "$jq_bin" -e --slurpfile a "$d/moved-back.json" '.overlay.selection.width == $a[0].overlay.selection.width + 30 and .overlay.selection.height == $a[0].overlay.selection.height + 20 and ([.editor.shapes[].box] == [$a[0].editor.shapes[].box])' "$d/resized.json" > /dev/null \
    || fail "--capture-annotate: the handle did not grow the region by 30x20 with the shapes held: $("$jq_bin" -c '{s: .overlay.selection, boxes: [.editor.shapes[].box]}' "$d/resized.json")"
  expect_jq "$d/window.json" '.editor.open and .editor.where == "file" and .lastWindow == "frame" and .overlay.open == false' "--capture-annotate: a window click did not open the editor on the window's frame" '{editor: .editor.where, lastWindow, overlay: .overlay.open}'
  expect_jq "$d/window-closed.json" '.lastCancelled == true' "--capture-annotate: Escape in the window's editor did not cancel the shot"
  expect_jq "$d/window-saved.json" '.lastError == "" and .lastWindow == "frame"' "--capture-annotate: Return in the window's editor did not save the frame" '{lastError, lastWindow}'
  local wf ww wh fw fh
  wf=$("$jq_bin" -r .lastPath "$d/window-saved.json")
  read -r ww wh <<< "$("$jq_bin" -r --argjson s "${out_scale:-1}" '[.[] | select(.class == "formalshell-annotate-ocr")][0] | "\(.size[0] * $s | round) \(.size[1] * $s | round)"' "$d/clients.json")"
  read -r fw fh <<< "$("$convert_bin" "$wf" -format '%w %h' info: 2>/dev/null)"
  [ $(( fw - ww )) -gt 16 ] && [ $(( fw - ww )) -eq $(( fh - wh )) ] || fail "--capture-annotate: the window's saved frame is ${fw}x${fh}, the window ${ww}x${wh} with no even shadow margin round it"
  echo "SMOKE_CAPTURE_ANNOTATE_WINDOW $wf (${fw}x${fh}, the window ${ww}x${wh})"

  # The export, at each shape's own pixels.
  e=$("$jq_bin" -r .lastPath "$d/exported.json")
  [ -s "$e" ] || fail "--capture-annotate: Return wrote no file: $("$jq_bin" -c . "$d/exported.json")"
  cp "$e" "$d/exported.png"
  echo "SMOKE_CAPTURE_ANNOTATE_EXPORT $d/exported.png"
  # The export carries an alpha channel, which ImageMagick's means weigh in.
  "$convert_bin" "$e" -alpha off "$d/exported-rgb.png"
  e=$d/exported-rgb.png
  read -r cx cy w h < <("$jq_bin" -r '.editor.crop | "\(.x) \(.y) \(.width) \(.height)"' "$d/resized.json")
  read -r x y < <(png_dims "$e")
  [ "$x $y" = "$w $h" ] || fail "--capture-annotate: the export is ${x}x$y, the crop ${w}x$h"
  sbox() { "$jq_bin" -r --arg k "$1" --argjson n "${2:-0}" "[.editor.shapes[] | select(.kind == \$k)][\$n].box | map_values(floor) | $3" "$d/resized.json"; }
  red() {
    local rgb
    read -r r g b <<< "$(capture_annotate_ink "$e" "$(( $2 - cx ))" "$(( $3 - cy ))")"
    echo "$1 ink at ($2, $3): $r $g $b"
    [ "$r" -ge 150 ] && [ "$g" -le 90 ] && [ "$b" -le 90 ] || fail "--capture-annotate: no strawberry ink on the $1 at ($2, $3) of the export: $r $g $b"
  }
  read -r x y < <(sbox rect 0 '"\(.x) \(.y + .height / 2 | floor)"'); red rect "$x" "$y"
  read -r x y < <(sbox ellipse 0 '"\(.x) \(.y + .height / 2 | floor)"'); red ellipse "$((x + 1))" "$y"
  read -r x y < <(sbox arrow 0 '"\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"'); red arrow "$x" "$y"
  read -r x y < <(sbox line 0 '"\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"'); red line "$x" "$y"
  read -r x y < <(sbox pen 0 '"\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"'); red pen "$x" "$y"
  read -r x y < <(sbox marker 0 '"\(.x + .width / 2 - 12 | floor) \(.y + .height / 2 | floor)"'); red marker "$x" "$y"
  read -r x y < <(sbox highlighter 0 '"\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"')
  read -r r g b <<< "$(capture_annotate_ink "$e" "$(( x - cx ))" "$(( y - cy ))")"
  echo "highlighter at ($x, $y): $r $g $b"
  # Over the spotlight's dim, so a dark red: redder than the grey under it.
  [ "$r" -ge $(( g + 10 )) ] && [ "$r" -ge $(( b + 8 )) ] && [ "$r" -le 200 ] || fail "--capture-annotate: the highlighter is not a multiplied red: $r $g $b"

  # Text, read back.
  read -r x y w h < <(sbox text 0 '"\(.x) \(.y) \(.width) \(.height)"')
  "$convert_bin" "$e" -crop "$(( w + 16 ))x$(( h + 16 ))+$(( x - cx - 8 ))+$(( y - cy - 8 ))" +repage -negate -scale 300% "$d/text.png"
  "$tesseract_bin" "$d/text.png" "$d/text" --psm 7 > /dev/null 2>&1
  echo "SMOKE_CAPTURE_ANNOTATE_TEXT $d/text.png"
  echo "text box ${w}x$h+$x+$y read: $(cat "$d/text.txt" 2>/dev/null)"
  grep -q HELLO "$d/text.txt" || fail "--capture-annotate: tesseract read '$(tr -d '\n' < "$d/text.txt")' off the text box, not HELLO"

  # The mosaic: unlike the screen, and one colour a block.
  read -r x y w h < <(sbox mosaic 0 '"\(.x) \(.y) \(.width) \(.height)"')
  block=$("$jq_bin" -r ".editor.block | floor" "$d/resized.json")
  w=$(( w / block * block )); h=$(( h / block * block ))
  "$convert_bin" "$e" -crop "${w}x$h+$(( x - cx ))+$(( y - cy ))" +repage "$d/mosaic.png"
  "$convert_bin" "$d/bare.png" -crop "${w}x$h+$x+$y" +repage "$d/mosaic-ref.png"
  "$convert_bin" "$d/mosaic.png" -filter point -sample "$(( w / block ))x$(( h / block ))!" -sample "${w}x$h!" "$d/mosaic-blocks.png"
  area=$(( w * h ))
  got=$(diff_px "$d/mosaic.png" "$d/mosaic-ref.png" 10)
  ref=$(diff_px "$d/mosaic.png" "$d/mosaic-blocks.png" 6)
  echo "mosaic ${w}x$h block $block: $got px off the screen, $ref px off its own blocks"
  [ "$got" -ge $(( area / 3 )) ] || fail "--capture-annotate: the mosaic differs from the screen in only $got of $area pixels"
  [ "$ref" -le $(( area / 20 )) ] || fail "--capture-annotate: the mosaic is not one colour a $block px block: $ref of $area pixels off"

  # The spotlight: the grey outside it darker, the checker inside as it was.
  read -r x y w h < <(sbox spotlight 0 '"\(.x) \(.y) \(.width) \(.height)"')
  mean_in=$(patch_mean "$e" "20x20+$(( x + w / 2 - 10 - cx ))+$(( y + h / 2 - 10 - cy ))")
  ref=$(patch_mean "$d/bare.png" "20x20+$(( x + w / 2 - 10 ))+$(( y + h / 2 - 10 ))")
  mean_out=$(patch_mean "$e" "20x20+8+8")
  got=$(patch_mean "$d/bare.png" "20x20+$(( cx + 8 ))+$(( cy + 8 ))")
  echo "spotlight: inside $mean_in (screen $ref), outside $mean_out (screen $got)"
  [ "$mean_out" -le $(( got * 6 / 10 )) ] || fail "--capture-annotate: the spotlight did not darken outside it: $mean_out against $got"
  [ $(( mean_in - ref )) -le 60 ] && [ $(( ref - mean_in )) -le 60 ] || fail "--capture-annotate: the spotlight darkened its inside: $mean_in against $ref"

  # The overlay's frame is the export, over the crop.
  "$convert_bin" "$d/place-resized.png" -crop "$(png_dims "$e" | tr ' ' x)+$cx+$cy" +repage "$d/overlay-crop.png"
  got=$(diff_px "$d/overlay-crop.png" "$e" 12)
  read -r w h < <(png_dims "$e")
  echo "overlay against export: $got of $(( w * h )) pixels apart"
  [ "$got" -le $(( w * h / 50 )) ] || fail "--capture-annotate: the overlay's crop differs from the export in $got pixels"

  # Copy text.
  grep -q 'FORMALSHELL' "$d/ocr-clipboard.txt" || fail "--capture-annotate: Copy text put '$(cat "$d/ocr-clipboard.txt")' on the clipboard, capture status $("$jq_bin" -c . "$d/ocr-capture.json"), the layer $("$jq_bin" -c '.editor.textLayer | del(.wordBoxes)' "$d/ocr-read.json")"

  # The text layer.
  expect_jq "$d/resized.json" '(.editor.textLayer.crop | map_values(round)) == (.editor.crop | map_values(round))' "--capture-annotate: the resized region's text layer reads another crop" '{layer: .editor.textLayer.crop, crop: .editor.crop}'
  expect_jq "$d/text-tool.json" '.editor.tool == "select-text" and .editor.textLayer.state == "ready" and any(.editor.textLayer.wordBoxes[]; .text == "EDITOR")' "--capture-annotate: Shift+T did not pick the text tool over a read picture" '{tool: .editor.tool, layer: (.editor.textLayer | del(.wordBoxes))}'
  expect_jq "$d/text-word.json" '.editor.textLayer.selectedText == "EDITOR" and (.editor.textLayer.highlight | length) == 1' "--capture-annotate: the drag did not select EDITOR" '.editor.textLayer | del(.wordBoxes)'
  expect_jq "$d/text-word.json" '.editor.textLayer as $l | [$l.wordBoxes[] | select(.text == "EDITOR")][0] as $w | $l.highlight[0] as $h | $h.y <= $w.y and $h.y + $h.height >= $w.y + $w.height and $h.height <= $w.height * 1.6' "--capture-annotate: EDITOR's band is not a line's height round the word" '.editor.textLayer.highlight'
  [ "$(cat "$d/text-clipboard.txt")" = EDITOR ] || fail "--capture-annotate: Ctrl+C put '$(cat "$d/text-clipboard.txt")' on the clipboard, not EDITOR"
  expect_jq "$d/text-toasts.json" 'any(.[]; .summary == "TEXT COPIED" and .body == "EDITOR")' "--capture-annotate: Ctrl+C raised no TEXT COPIED toast naming EDITOR" .
  expect_jq "$d/text-double.json" '.editor.textLayer.selectedText == "TEXT"' "--capture-annotate: a double click did not take the word TEXT" .editor.textLayer.selectedText
  expect_jq "$d/text-triple.json" '.editor.textLayer.selectedText == "FORMALSHELL EDITOR TEXT" and (.editor.textLayer.highlight | length) == 1' "--capture-annotate: a triple click did not take the line as one band" '.editor.textLayer | {selectedText, highlight}'
  expect_jq "$d/text-pan.json" '.editor.zoom > 1.2 and .editor.textLayer.selectedText == "FORMALSHELL EDITOR TEXT"' "--capture-annotate: zooming and panning lost the line's selection" '{zoom: .editor.zoom, sel: .editor.textLayer.selectedText}'
  expect_jq "$d/text-escaped.json" '.editor.open and .editor.textLayer.selection == null' "--capture-annotate: Escape did not clear the selection with the editor left open" '{open: .editor.open, sel: .editor.textLayer.selection}'
  # band <status> <grow>: the first highlight band in the frame's pixels,
  # grown <grow> px each way, as an ImageMagick geometry.
  band() { "$jq_bin" -r --argjson s "${out_scale:-1}" --argjson g "$2" '.editor as $e | $e.textLayer.highlight[0] | [($e.view.x + .x * $e.view.scale) * $s, ($e.view.y + .y * $e.view.scale) * $s, .width * $e.view.scale * $s, .height * $e.view.scale * $s] | map(round) | "\(.[2] + $g * 2)x\(.[3] + $g * 2)+\(.[0] - $g)+\(.[1] - $g)"' "$d/$1.json"; }
  # lit <with> <without> <status> <name>: the band, a pixel in from its
  # edge, changes most of its pixels between the two frames, and the ring
  # from 2px to 6px round it next to none.
  lit() {
    local inner near outer gi gn go ai an ao
    inner=$(band "$3" -1); near=$(band "$3" 2); outer=$(band "$3" 6)
    for g in inner near outer; do
      "$convert_bin" "$d/$1" -crop "${!g}" +repage "$d/$4-$g-a.png"; "$convert_bin" "$d/$2" -crop "${!g}" +repage "$d/$4-$g-b.png"
    done
    gi=$(diff_px "$d/$4-inner-a.png" "$d/$4-inner-b.png" 3); gn=$(diff_px "$d/$4-near-a.png" "$d/$4-near-b.png" 3); go=$(diff_px "$d/$4-outer-a.png" "$d/$4-outer-b.png" 3)
    ai=$(png_dims "$d/$4-inner-a.png" | awk '{print $1 * $2}'); an=$(png_dims "$d/$4-near-a.png" | awk '{print $1 * $2}'); ao=$(png_dims "$d/$4-outer-a.png" | awk '{print $1 * $2}')
    echo "$4 highlight $(band "$3" 0): $gi of $ai pixels lit, $(( go - gn )) of $(( ao - an )) in the ring round it"
    [ "$gi" -ge $(( ai * 6 / 10 )) ] || fail "--capture-annotate: the $4 highlight lights $gi of the $ai pixels of its own band at $inner"
    [ $(( go - gn )) -le $(( (ao - an) / 20 )) ] || fail "--capture-annotate: the $4 highlight spills $(( go - gn )) pixels past its band at $(band "$3" 0)"
  }
  echo "EDITOR read at $("$jq_bin" -c '[.editor.textLayer.wordBoxes[] | select(.text == "EDITOR")][0]' "$d/text-word.json"), its band $("$jq_bin" -c '.editor.textLayer.highlight[0]' "$d/text-word.json")"
  lit text-word.png text-none.png text-word word
  lit text-pan.png text-pan-none.png text-pan panned
  read -r w h < <(png_dims "$d/text-before.png")
  got=$(diff_px "$d/text-export.png" "$d/text-before.png" 3)
  echo "text layer export: $got of $(( w * h )) pixels off the shot"
  [ "$got" -le $(( w * h / 2000 )) ] || fail "--capture-annotate: the written shot carries $got pixels of the text layer"

  # The editor on a file.
  f=$("$jq_bin" -r .lastPath "$d/file-shot.json")
  expect_jq "$d/file-open.json" ".editor.path == \"$f\" and .editor.zoom == 1" "--capture-annotate: the thumbnail click did not open the shot in the editor" .editor
  expect_jq "$d/file-zoom.json" '.editor.zoom > 1.2' "--capture-annotate: Ctrl+wheel did not zoom" .editor.zoom
  "$jq_bin" -e --slurpfile a "$d/file-zoom.json" '(.editor.pan.x - $a[0].editor.pan.x) > 60 and (.editor.pan.y - $a[0].editor.pan.y) > 25' "$d/file-pan.json" > /dev/null \
    || fail "--capture-annotate: Space+drag did not pan 80,40: $("$jq_bin" -c .editor.pan "$d/file-zoom.json") then $("$jq_bin" -c .editor.pan "$d/file-pan.json")"
  expect_jq "$d/file-fit.json" '.editor.zoom == 1 and .editor.pan.x == 0 and .editor.pan.y == 0' "--capture-annotate: Ctrl+0 did not fit" '{zoom: .editor.zoom, pan: .editor.pan}'
  expect_jq "$d/file-done.json" '.editor.open == false' "--capture-annotate: Return left the file's editor up"
  [ "$(png_dims "$f")" = "$(png_dims "$d/file-before.png")" ] || fail "--capture-annotate: writing back changed the file's size"
  read -r x y < <("$jq_bin" -r '.editor.shapes[0].box | map_values(floor) | "\(.x) \(.y + .height / 2 | floor)"' "$d/file-shapes.json")
  read -r r g b <<< "$(capture_annotate_ink "$f" "$x" "$y")"
  [ "$r" -ge 150 ] && [ "$g" -le 90 ] || fail "--capture-annotate: the written file has no rect at ($x, $y): $r $g $b"
  read -r r g b <<< "$(capture_annotate_ink "$d/undo.png" "$x" "$y")"
  [ "$r" -lt 150 ] || [ "$g" -gt 90 ] || fail "--capture-annotate: an undone rect is in the file: $r $g $b"
  expect_jq "$d/undo-history.json" '.editor.shapes == [] and .editor.redo == 1' "--capture-annotate: Z left the file's rect" .editor.shapes
  read -r r g b <<< "$(capture_annotate_ink "$d/redo.png" "$x" "$y")"
  [ "$r" -ge 150 ] && [ "$g" -le 90 ] || fail "--capture-annotate: a redone rect is not in the file: $r $g $b"
  echo "SMOKE_CAPTURE_ANNOTATE_WRITTEN $f"

  # What the overlay keeps.
  expect_jq "$d/state.json" '.capture.color == "strawberry" and .capture.tool == "rect" and .capture.width == 1' "--capture-annotate: state.json did not keep the colour, tool and width" .capture
}
