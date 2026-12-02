# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture-scroll: a long shot (docs/superpowers/specs/2026-12-02-capture.md
# §6) over a floating foot running a pager of its own: a two-line header and
# a status line that hold still, 400 numbered rows between them, scrolled
# a row a notch off the wheel reports foot sends it (SGR mouse mode: this
# rig's foot sends a program on the alternate screen no arrow keys for a
# wheel). Real wheel notches off dev/vpointer.py, real keys
# off wtype, `screenshot status`'s `scroll` and `editor` only read:
#
# - a region dragged over the pager under `screenshot annotate ""` and a
#   rect drawn in it; one notch inside the selection starting the shot
#   (`scroll.state` capturing, source region), notches after it reaching
#   the pager through the overlay's cut input region; scrolling back over
#   captured rows growing nothing; forty notches at once dropping the frame
#   with the "scroll back to recover overlap" reason and thirty-nine back
#   joining again; three seconds of nothing still capturing;
# - the strip card's Finish clicked: the editor on the file-style card
#   with the rect carried over, then Return writing the picture: its size
#   the strip's, tesseract reading every numbered row once and in order,
#   the header and the status line once each;
# - a second shot cancelled by Escape: the selection, the rect and the
#   editor in place as they were before the first notch.
#
# The strip card mid-shot, the card alone, the file-style card and the
# written picture are photographed.
leg_capture_scroll_flag="--capture-scroll"
leg_capture_scroll_order=209
leg_capture_scroll_compositors="hyprland"
leg_capture_scroll_needs="file jq foot wtype python3 convert tesseract"
leg_capture_scroll_claims="pointer screen=shared"

leg_capture_scroll_fixture() {
  settings_pin '.screenshot.thumbnail = false'
}

capture_scroll_dir="$shot_dir/capture-scroll"

leg_capture_scroll_timing() {
  leg_timing 120
}

leg_capture_scroll_drive() {
  local script="$shot_dir/capture-scroll-drive.sh"
  mkdir -p "$capture_scroll_dir"
  cat > "$capture_scroll_dir/pager.py" <<'EOS'
import os, select, sys, termios, tty

WORDS = ["amber", "basalt", "cobalt", "dune", "ember", "fjord", "glacier", "harbor", "indigo", "juniper", "kelp", "lagoon", "meadow"]
ROWS = [f"ROW {i:03d} {WORDS[i % 13]} {WORDS[(i * 5) % 13]} {'.' * (i % 9)}" for i in range(1, 401)]
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
out = sys.stdout
out.write("\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1006h")
top, size = 0, None
try:
    while True:
        now = os.get_terminal_size()
        ready = select.select([fd], [], [], 0.2)[0]
        moved = False
        if ready:
            keys = os.read(fd, 4096)
            if b"q" in keys:
                break
            step = keys.count(b"[<65;") - keys.count(b"[<64;")
            moved = step != 0
            top += step
        if not moved and now == size:
            continue
        size = now
        body = max(1, now.lines - 3)
        top = max(0, min(top, len(ROWS) - body))
        lines = ["  FORMALSHELL LONG SHOT", "  " + "=" * 21]
        lines += ["  " + r for r in ROWS[top:top + body]]
        frame = "\x1b[H" + "".join(l[: now.columns] + "\x1b[K\r\n" for l in lines)
        frame += "\x1b[7m  FIXTURE FOOTER" + " " * max(0, now.columns - 16) + "\x1b[0m"
        out.write(frame)
        out.flush()
finally:
    out.write("\x1b[?1006l\x1b[?1000l\x1b[?25h\x1b[?1049l")
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
EOS
  {
    printf 'vpointer=%q\nd=%q\nfoot=%q\n' "$PWD/dev/vpointer.py" "$capture_scroll_dir" "$foot_bin"
    cat <<'EOS'
vp() { "$python3_bin" "$vpointer" "$@" > /dev/null 2>&1; }
read -r LW LH <<< "$("$wmctl_bin" -j monitors | "$jq_bin" -r '.[0] | "\((.width / .scale) | round) \((.height / .scale) | round)"')"
press() { vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 40 up; sleep 0.4; }
drag() {
  local i steps=()
  for i in 1 2 3 4 5 6 7 8; do
    steps+=(at $(( $1 + ($3 - $1) * i / 8 )) $(( $2 + ($4 - $2) * i / 8 )) "$LW" "$LH" wait 30)
  done
  vp at "$1" "$2" "$LW" "$LH" wait 80 down wait 60 "${steps[@]}" wait 60 up
  sleep 0.4
}
key() { "$wtype_bin" "$@"; sleep 0.35; }
st() { call screenshot status > "$d/$1.json" 2>&1; }
ready() { until_jq 15 "$d/wait.json" '.overlay.open == true' call screenshot status; sleep 0.3; }
button() {
  local x y
  read -r x y <<< "$("$jq_bin" -r --arg b "$1" '.editor.buttons[$b] | "\(.x + .width / 2 | floor) \(.y + .height / 2 | floor)"' "$d/$2.json")"
  press "$x" "$y"
}

# The pager, floating on the left, so the strip card has the bottom right.
wx=40; wy=60; ww=$(( LW * 55 / 100 )); wh=$(( LH - 140 ))
sel="window = 'class:^(formalshell-long)\$'"
"$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot --app-id=formalshell-long --font=monospace:size=12 $python3_bin $d/pager.py]==])" > /dev/null 2>&1
until_window formalshell-long 10
"$wmctl_bin" dispatch "hl.dsp.window.float({ $sel, action = 'enable' })" > /dev/null 2>&1
"$wmctl_bin" dispatch "hl.dsp.window.resize({ x = $ww, y = $wh, $sel })" > /dev/null 2>&1
"$wmctl_bin" dispatch "hl.dsp.window.move({ x = $wx, y = $wy, $sel })" > /dev/null 2>&1
"$wmctl_bin" dispatch "hl.dsp.focus({ $sel })" > /dev/null 2>&1
sleep 1
"$grim_bin" "$d/scene.png"
x0=$(( wx + 6 )); y0=$(( wy + 6 )); x1=$(( wx + ww - 6 )); y1=$(( wy + wh - 6 ))
cx=$(( (x0 + x1) / 2 )); cy=$(( (y0 + y1) / 2 ))
# In from outside the selection each time: the compositor picks the
# surface under the pointer again on motion alone, so a notch after the
# input region is cut would still reach the overlay.
notch() {
  vp at $(( x1 + 30 )) "$cy" "$LW" "$LH" wait 40 at "$cx" "$cy" "$LW" "$LH" wait 40 notch "$1"
  sleep "${2:-0.8}"
}
# held <name>: the overlay up, the region dragged over the pager and a rect
# drawn in its right half.
held() {
  call screenshot annotate "" > /dev/null 2>&1
  ready
  drag "$x0" "$y0" "$x1" "$y1"
  until_jq 10 "$d/$1-held.json" '.editor.open and .editor.where == "place"' call screenshot status
  key -k r
  drag $(( x1 - 140 )) $(( y0 + 80 )) $(( x1 - 40 )) $(( y0 + 140 ))
  st "$1"
}

held placed
notch 1
until_jq 10 "$d/started.json" '.scroll.state == "capturing" and .scroll.frames >= 1' call screenshot status
for _ in 1 2 3 4 5 6; do notch 3; done
st scrolled
"$grim_bin" "$d/strip.png"
notch -2; notch -2
st back
notch 40 1.2
until_jq 8 "$d/drop.json" '.scroll.dropped >= 1' call screenshot status
f=$("$jq_bin" -r '.scroll.frames' "$d/drop.json")
notch -39 1.2
until_jq 8 "$d/recovered.json" ".scroll.frames > $f" call screenshot status
for _ in 1 2 3; do notch 3; done
sleep 3
st paused
"$grim_bin" "$d/paused.png"
button finish paused
until_jq 20 "$d/finished.json" '.editor.open and .editor.where == "file"' call screenshot status
sleep 0.5
"$grim_bin" "$d/finished.png"
key -k Return
until_jq 20 "$d/done.json" '.editor.open == false and .capturing == false' call screenshot status

held cancel-before
notch 1
until_jq 10 "$d/cancel-started.json" '.scroll.state == "capturing"' call screenshot status
notch 2; notch 2
"$grim_bin" "$d/cancel-live.png"
key -k Escape
until_jq 10 "$d/cancel-after.json" '.scroll.state == "cancelled"' call screenshot status
sleep 0.4
"$grim_bin" "$d/cancel-restored.png"
key -k Escape
EOS
  } | write_script "$script"
  wm_exec_once "bash $script"
}

leg_capture_scroll_assert() {
  local d="$capture_scroll_dir" f w h s rows width nums n dups first last want missing card
  png_dims() { "$file_bin" -b "$1" | sed -n 's/.*PNG image data, \([0-9]*\) x \([0-9]*\).*/\1 \2/p'; }
  echo "SMOKE_CAPTURE_SCROLL_SCENE $d/scene.png"
  for f in strip paused finished cancel-live cancel-restored; do
    if [ -f "$d/$f.png" ]; then echo "SMOKE_CAPTURE_SCROLL_$(tr a-z- A-Z_ <<< "$f") $d/$f.png"; fi
  done
  for f in "$d"/*.json; do echo "SMOKE_CAPTURE_SCROLL_JSON_$(basename "$f" .json | tr a-z- A-Z_) $f"; done
  [ -s "$d/started.json" ] || fail "--capture-scroll: the drive never started a long shot"
  expect_jq "$d/started.json" '.scroll.state == "capturing" and .scroll.source == "region"' "--capture-scroll: a notch inside the selection did not start a region long shot" .scroll
  expect_jq "$d/scrolled.json" '.scroll.frames >= 4 and .scroll.preview != null and .scroll.header > 0 and .scroll.footer > 0' "--capture-scroll: the scrolled pager did not join frames with its header and status line fixed" .scroll
  card=$("$jq_bin" -r --argjson s "${out_scale:-1}" '.editor.toolbar | [.width, .height, .x, .y] | map(. * $s | round) | "\(.[0])x\(.[1])+\(.[2])+\(.[3])"' "$d/scrolled.json")
  "$convert_bin" "$d/strip.png" -crop "$card" +repage "$d/strip-card.png"
  echo "SMOKE_CAPTURE_SCROLL_CARD $d/strip-card.png"
  expect_jq "$d/scrolled.json" '.editor.buttons.finish != null and .editor.buttons.cancel != null' "--capture-scroll: the strip card carries no Finish and Cancel" .editor.buttons
  "$jq_bin" -e --slurpfile a "$d/scrolled.json" '.scroll.rows == $a[0].scroll.rows' "$d/back.json" > /dev/null \
    || fail "--capture-scroll: scrolling back over captured rows grew the strip from $("$jq_bin" .scroll.rows "$d/scrolled.json") to $("$jq_bin" .scroll.rows "$d/back.json")"
  expect_jq "$d/drop.json" '.scroll.reason | test("scroll back to recover overlap")' "--capture-scroll: forty notches at once were not dropped with the recover reason" .scroll
  expect_jq "$d/recovered.json" '.scroll.state == "capturing"' "--capture-scroll: scrolling back did not join again" .scroll
  expect_jq "$d/paused.json" '.scroll.state == "capturing"' "--capture-scroll: three seconds of nothing ended the shot" .scroll
  expect_jq "$d/finished.json" '(.editor.shapes | length) == 1 and .editor.shapes[0].kind == "rect"' "--capture-scroll: the rect did not come over to the stitched picture" .editor.shapes
  expect_jq "$d/done.json" '.lastError == "" and .lastPath != "" and .scroll.state == "finished"' "--capture-scroll: Return did not write the stitched picture" '{lastError, lastPath, scroll}'
  f=$("$jq_bin" -r .lastPath "$d/done.json")
  [ -f "$f" ] || fail "--capture-scroll: no picture at '$f'"
  echo "SMOKE_CAPTURE_SCROLL_PICTURE $f"
  read -r w h <<< "$(png_dims "$f")"
  rows=$("$jq_bin" -r .scroll.rows "$d/paused.json"); width=$("$jq_bin" -r .scroll.width "$d/paused.json")
  echo "capture-scroll: picture ${w}x$h, strip ${width}x$rows, $("$jq_bin" -c '.scroll | {frames, dropped, header, footer, offset}' "$d/paused.json")"
  [ "$w" = "$width" ] && [ "$h" = "$rows" ] || fail "--capture-scroll: the picture is ${w}x$h, the strip ${width}x$rows"
  s=$("$jq_bin" -r '.editor.crop.height' "$d/placed.json")
  [ "$h" -ge $(( s * 3 / 2 )) ] || fail "--capture-scroll: the picture is $h tall, the selection $s"

  # Every row once, in order, the header and the status line once.
  "$convert_bin" "$f" -alpha off -colorspace Gray -negate -bordercolor gray50 -border 24 -scale 200% "$d/ocr.png"
  # One block keeps the rows in reading order; the status line, inverted,
  # only reads under the page layout and off the picture's edge.
  "$tesseract_bin" "$d/ocr.png" "$d/ocr" --psm 6 > /dev/null 2>&1
  "$tesseract_bin" "$d/ocr.png" "$d/ocr-page" --psm 4 > /dev/null 2>&1
  echo "SMOKE_CAPTURE_SCROLL_OCR $d/ocr.txt"
  # The face's slashed zero reads as @ or O.
  nums=$(grep -oE 'ROW [0-9@OoIl]{3}' "$d/ocr.txt" | awk '{ print $2 }' | tr '@OoIl' '00011' | awk '{ print $1 + 0 }' || true)
  n=$(wc -l <<< "$nums")
  dups=$(sort -n <<< "$nums" | uniq -d | tr '\n' ' ')
  first=$(head -1 <<< "$nums"); last=$(tail -1 <<< "$nums")
  want=$(( last - first + 1 ))
  missing=$(( want - $(sort -nu <<< "$nums" | wc -l) ))
  echo "capture-scroll: tesseract read rows $first to $last, $n of $want, duplicated [$dups], $missing missing"
  [ -z "$dups" ] || fail "--capture-scroll: rows $dups appear twice in the stitched picture"
  sort -nc <<< "$nums" 2> /dev/null || fail "--capture-scroll: the rows are out of order: $(tr '\n' ' ' <<< "$nums")"
  [ "$want" -ge 40 ] || fail "--capture-scroll: the picture holds rows $first to $last only"
  [ "$missing" -le $(( want / 20 + 2 )) ] || fail "--capture-scroll: $missing of rows $first to $last are not in the picture"
  [ "$(grep -c 'FORMALSHELL LONG SHOT' "$d/ocr-page.txt")" = 1 ] || fail "--capture-scroll: the header is in the picture $(grep -c 'FORMALSHELL LONG SHOT' "$d/ocr-page.txt") times"
  [ "$(grep -c 'FIXTURE FOOTER' "$d/ocr-page.txt")" = 1 ] || fail "--capture-scroll: the status line is in the picture $(grep -c 'FIXTURE FOOTER' "$d/ocr-page.txt") times"

  # Cancel puts the shot back as it was.
  "$jq_bin" -e --slurpfile a "$d/cancel-before.json" '.editor.open and .editor.where == "place" and .editor.crop == $a[0].editor.crop and (.editor.shapes | map(.box)) == ($a[0].editor.shapes | map(.box)) and (.editor.shapes | length) == 1' "$d/cancel-after.json" > /dev/null \
    || fail "--capture-scroll: Escape did not put the selection and the rect back: before $("$jq_bin" -c '.editor | {crop, shapes: [.shapes[].box]}' "$d/cancel-before.json"), after $("$jq_bin" -c '.editor | {open, where, crop, shapes: [.shapes[]?.box]}' "$d/cancel-after.json")"
}
