# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --capture-thumb drives the capture thumbnail
# (docs/superpowers/specs/2026-12-02-capture.md §4) with a real pointer
# (wlrctl, dev/vpointer.py) after `screenshot full` shots, `screenshot
# status`'s `thumbnail` block read back at each step, with
# `screenshot.thumbnailSeconds` pinned to 3, over a flat blue wallpaper so
# the card's border and cast stand off the desktop in every frame:
#
# - place and size: one `formalshell:capture-thumb` overlay layer, the card
#   at most 240 by 160 at the output's own aspect, `screenPadding` (12) off
#   the output's right and bottom edges, no toast for the shot, and in the
#   frame the box that differs from the bare desktop holding the card;
# - the slide in at a tenth speed (`debug motionScale 1000`), a burst with a
#   frame where the card is part way in from the right edge;
# - the timeout with the pointer away, and the pointer parked on the card
#   holding it past the timeout, leaving once the pointer goes;
# - a click opening the shot in the editor (`screenshot status`'s
#   `editor` on that path), the card leaving;
# - a real right click opening the menu (photographed) and a real click on
#   each row but Pin (--capture-pin's): Edit (the editor on the path), Copy
#   (image/png back on the clipboard over text set after the shot), Show in
#   folder (the shim gets the directory), Delete (the file gone) and Close
#   (the file kept);
# - two fingers right (`hfinger`): 22px springing back with the card off
#   its place mid-gesture (photographed) and one popup still up, 67px
#   closing it; a sideways wheel notch closing it; two fingers down
#   (`finger`, photographed mid-gesture) deleting the file and putting back
#   the text the clipboard held before the shot;
# - a held press dragged onto dev/droptarget.py's window, which takes the
#   drop as `text/uri-list` and logs the shot's file URI, the card fading;
# - a recording of the still screen stopped clean (no kill, no error, the
#   frame wf-recorder waits for coming from the shell's own stop), its
#   thumbnail (photographed) with the preview frame drawn, its Make GIF row
#   converting it and Play reaching the shimmed player;
# - a second shot replacing the first, one layer with the new path;
# - `screenshot thumbnail`'s words: `menu`, `dismiss`, an unknown one and
#   one with no thumbnail up answering their error strings.
leg_capture_thumb_flag="--capture-thumb"
leg_capture_thumb_order=206
leg_capture_thumb_compositors="hyprland"
leg_capture_thumb_needs="wl-copy wl-paste wlrctl python3 jq convert"
leg_capture_thumb_claims="pointer clipboard recording.noDmabuf=true screen=shared"

capture_thumb_dir="$shot_dir/capture-thumb"
capture_thumb_shim_dir="$shot_dir/capture-thumb-shim"
capture_thumb_open_log="$capture_thumb_dir/xdg-open.log"
capture_thumb_drop_log="$capture_thumb_dir/drop.log"

leg_capture_thumb_fixture() {
  # Software rendering has no GPU buffer for wf-recorder to import.
  settings_pin '.screenshot.thumbnailSeconds = 3 | .recording.noDmabuf = true'
  mkdir -p "$capture_thumb_dir" "$capture_thumb_shim_dir"
  cat > "$capture_thumb_shim_dir/xdg-open" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >> "$capture_thumb_open_log"
EOF
  chmod +x "$capture_thumb_shim_dir/xdg-open"
  flat_wallpaper "$capture_thumb_dir/wall.png" '#3b6fd6'
  # Hyprland and the shell inherit this PATH (dev/smoke.sh's clipssh note).
  export PATH="$capture_thumb_shim_dir:$PATH"
}

leg_capture_thumb_timing() {
  leg_timing 170
}

leg_capture_thumb_drive() {
  local script="$shot_dir/capture-thumb-drive.sh"
  {
    echo '#!/usr/bin/env bash'
    printf 'd=%q\nvpointer=%q\ndroptarget=%q\nopen_log=%q\ndrop_log=%q\nlw=%q\nlh=%q\n' \
      "$capture_thumb_dir" "$PWD/dev/vpointer.py" "$PWD/dev/droptarget.py" \
      "$capture_thumb_open_log" "$capture_thumb_drop_log" "$logical_w" "$logical_h"
    cat <<'EOF'
vp() { "$python3_bin" "$vpointer" "$@" >> "$d/vpointer.txt" 2>&1; }
st() { call screenshot status > "$d/$1.json" 2>&1; }
away() { park $((lw / 2)) $((lh / 3)); sleep 0.3; }
# shot <name>: a full shot, its thumbnail in and at rest.
shot() {
  call screenshot full > "$d/$1-reply.txt" 2>&1
  until_jq 15 "$d/$1.json" '.capturing == false and .thumbnail.shown and .thumbnail.mapped and .thumbnail.path == .lastPath and (.thumbnail.swipe.x | length) < 0.5 and .thumbnail.leaving == null' call screenshot status
}
# oncard <name>: the pointer onto the middle of the card that status saw.
oncard() {
  read -r cx cy < <("$jq_bin" -r '.thumbnail.rect | "\(.x + (.width / 2 | floor)) \(.y + (.height / 2 | floor))"' "$d/$1.json")
  park "$cx" "$cy"
  sleep 0.4
}
# row <name> <id>: from the card's middle onto a menu row, one motion, so
# the pointer never leaves the surface.
row() {
  read -r rx ry < <("$jq_bin" -r --arg id "$2" '.thumbnail.menu.rows[] | select(.id == $id) | .rect | "\(.x + (.width / 2 | floor)) \(.y + (.height / 2 | floor))"' "$d/$1.json")
  "$wlrctl_bin" pointer move $((rx - cx)) $((ry - cy)) > /dev/null 2>&1
  sleep 0.3
  click
  sleep 0.2
  "$wlrctl_bin" pointer move $((cx - rx)) $((cy - ry)) > /dev/null 2>&1
}
menu() {
  click right
  until_jq 5 "$d/$1.json" '.thumbnail.menu.open and (.thumbnail.menu.rows | all(.rect != null))' call screenshot status
}
gone() { until_jq "${2:-6}" "$d/$1.json" '.thumbnail.shown == false' call screenshot status; }

call wallpaper set "$d/wall.png" > /dev/null 2>&1
until_wallpaper "$d/wall.png"
call screenshot thumbnail dismiss > "$d/none-reply.txt" 2>&1
away
"$grim_bin" "$d/bare.png" > /dev/null 2>&1

# Place, size and the frame at rest.
shot place
"$wmctl_bin" -j layers > "$d/place-layers.json" 2>&1
call notifications status > "$d/place-notifications.json" 2>&1
"$grim_bin" "$d/rest.png" > /dev/null 2>&1
call screenshot thumbnail bogus > "$d/bogus-reply.txt" 2>&1
call screenshot thumbnail menu > "$d/menu-ipc-reply.txt" 2>&1
st menu-ipc
call screenshot thumbnail dismiss > "$d/dismiss-reply.txt" 2>&1
gone dismissed

# The slide in at a tenth speed.
call debug motionScale 1000 > /dev/null 2>&1
call screenshot full > /dev/null 2>&1
until_jq 10 "$d/slide-start.json" '.thumbnail.shown' call screenshot status
# Paces a burst through a 10x slide.
burst "$d/slide" 16 0.2
until_jq 15 "$d/slide-rest.json" '.thumbnail.mapped and (.thumbnail.swipe.x | length) < 0.5' call screenshot status
call debug motionScale 100 > /dev/null 2>&1
call screenshot thumbnail dismiss > /dev/null 2>&1
gone slide-gone 10

# The timeout, then the hover holding it.
shot timeout
t0=$(date +%s%3N)
gone timeout-gone 12
echo $(( $(date +%s%3N) - t0 )) > "$d/timeout-ms.txt"
shot hover
oncard hover
# Waits past the 3s the thumbnail would have left after.
sleep 4.5
st hover-held
away
gone hover-gone 8

# A click opens the shot.
shot click
oncard click
click
gone click-gone
until_jq 10 "$d/click-editor.json" '.editor.open' call screenshot status
call screenshot cancel > /dev/null 2>&1

# The menu, a row at a time.
shot edit
oncard edit
menu edit-menu
"$grim_bin" "$d/menu.png" > /dev/null 2>&1
row edit-menu edit
gone edit-gone
until_jq 10 "$d/edit-editor.json" '.editor.open' call screenshot status
call screenshot cancel > /dev/null 2>&1
shot copy
"$wl_copy_bin" 'not a picture'
oncard copy
menu copy-menu
row copy-menu copy
for _ in $(seq 1 20); do
  "$wl_paste_bin" --list-types > "$d/copy-types.txt" 2>&1
  grep -q image/png "$d/copy-types.txt" && break
  sleep 0.25
done
st copy-after
menu folder-menu
row folder-menu folder
gone folder-gone
shot delete
oncard delete
menu delete-menu
row delete-menu delete
gone delete-gone
shot close
oncard close
menu close-menu
row close-menu close
gone close-gone

# Two fingers right: short springs back, long closes; a sideways notch.
shot swipe
oncard swipe
vp $(for _ in $(seq 10); do printf 'hfinger -2 wait 30 '; done)
"$grim_bin" "$d/swipe-mid.png" > /dev/null 2>&1
st swipe-mid
vp wait 200 hlift
sleep 1.5
st swipe-back
vp $(for _ in $(seq 10); do printf 'hfinger -6 wait 30 '; done)
vp wait 200 hlift
gone swipe-gone
shot wheel
oncard wheel
"$wlrctl_bin" pointer scroll 0 -15 > /dev/null 2>&1
gone wheel-gone

# Two fingers down: the file deleted and the clipboard put back.
away
"$wl_copy_bin" 'before the shot'
sleep 0.3
shot down
oncard down
vp $(for _ in $(seq 10); do printf 'finger -6 wait 30 '; done)
"$grim_bin" "$d/down-mid.png" > /dev/null 2>&1
st down-mid
vp wait 200 lift
gone down-gone
sleep 0.5
"$wl_paste_bin" --no-newline > "$d/down-clipboard.txt" 2>&1

# A drag onto a real drop target.
away
"$python3_bin" "$droptarget" fs-droptarget "$drop_log" > "$d/droptarget.txt" 2>&1 &
droptarget_pid=$!
until_window fs-droptarget
"$wmctl_bin" -j clients > "$d/drop-clients.json" 2>&1
read -r tx ty < <("$jq_bin" -r '[.[] | select(.class == "fs-droptarget")][0] | "\(.at[0] + (.size[0] / 2 | floor)) \(.at[1] + (.size[1] / 2 | floor))"' "$d/drop-clients.json")
shot drag
oncard drag
steps=$(for i in $(seq 12); do printf 'move %d %d wait 25 ' $(( (tx - cx) / 12 )) $(( (ty - cy) / 12 )); done)
vp down wait 80 move -4 -4 wait 40 move -4 -4 wait 40 $steps
st drag-mid
vp wait 300 up
for _ in $(seq 1 20); do grep -q finish "$drop_log" 2>/dev/null && break; sleep 0.25; done
gone drag-gone
kill "$droptarget_pid" 2>/dev/null

# A recording's thumbnail, Make GIF and Play.
away
call record start screen none > "$d/record-reply.txt" 2>&1
until_jq 15 "$d/record-active.json" '.active == true' call record status
# Frames for the recording to hold.
sleep 2
call record stop > /dev/null 2>&1
until_jq 8 "$d/record-stopped.json" '.active == false' call record status
until_jq 40 "$d/recording.json" '.thumbnail.shown and .thumbnail.kind == "recording" and .thumbnail.mapped and (.thumbnail.swipe.x | length) < 0.5' call screenshot status
"$grim_bin" "$d/recording.png" > /dev/null 2>&1
oncard recording
menu gif-menu
row gif-menu gif
until_jq 40 "$d/gif-status.json" '(.transcoding == false and ((.lastGifPath // "") | endswith(".gif"))) or .lastError != ""' call record status
st gif-after
menu play-menu
row play-menu play
gone play-gone

# A second shot replaces the first.
away
shot first
shot second
"$wmctl_bin" -j layers > "$d/second-layers.json" 2>&1
call screenshot thumbnail dismiss > /dev/null 2>&1
gone second-gone
EOF
  } | write_script "$script"
  wm_exec_once "bash $script"
}

leg_capture_thumb_assert() {
  local d=$capture_thumb_dir f w h x y ow oh box bx rest_x mid=""
  for f in bare rest menu swipe-mid down-mid recording; do
    [ -s "$d/$f.png" ] || fail "--capture-thumb: no frame at $d/$f.png"
  done
  echo "SMOKE_CAPTURE_THUMB_REST $d/rest.png"
  echo "SMOKE_CAPTURE_THUMB_MENU $d/menu.png"
  echo "SMOKE_CAPTURE_THUMB_SWIPE_MID $d/swipe-mid.png"
  echo "SMOKE_CAPTURE_THUMB_DOWN_MID $d/down-mid.png"
  echo "SMOKE_CAPTURE_THUMB_RECORDING $d/recording.png"
  "$jq_bin" -c '.thumbnail' "$d/place.json" 2>/dev/null || true

  # Place and size off status.
  read -r x y w h < <("$jq_bin" -r '.thumbnail.rect | "\(.x) \(.y) \(.width) \(.height)"' "$d/place.json" 2>/dev/null)
  [ -n "$h" ] || fail "--capture-thumb: no thumbnail rect after a shot: $(cat "$d/place.json" 2>/dev/null)"
  [ "$w" -le 240 ] && [ "$h" -le 160 ] || fail "--capture-thumb: the card is ${w}x$h, past 240x160"
  [ $(( w * logical_h * 100 / (h * logical_w) )) -ge 97 ] && [ $(( w * logical_h * 100 / (h * logical_w) )) -le 103 ] \
    || fail "--capture-thumb: the card's ${w}x$h is not the output's ${logical_w}x$logical_h aspect"
  [ $(( logical_w - x - w )) = 12 ] && [ $(( logical_h - y - h )) = 12 ] \
    || fail "--capture-thumb: the card sits $(( logical_w - x - w )) off the right and $(( logical_h - y - h )) off the bottom, not 12 and 12"
  "$jq_bin" -e "$layers_jq"'layer("formalshell:capture-thumb") | length == 1' "$d/place-layers.json" > /dev/null \
    || fail "--capture-thumb: no single formalshell:capture-thumb layer"
  "$jq_bin" -e '[.[] | .levels["3"][]? | select(.namespace == "formalshell:capture-thumb")] | length == 1' "$d/place-layers.json" > /dev/null \
    || fail "--capture-thumb: the thumbnail is not on the overlay layer"
  expect_jq "$d/place-notifications.json" '.popups == 0' "--capture-thumb: a shot with the thumbnail on raised a toast"
  expect_jq "$d/place.json" '.thumbnail.kind == "shot" and .thumbnail.picture and .thumbnail.held == false' "--capture-thumb: the shot's thumbnail is not a shot with its picture"

  # Place off the frame: what differs from the bare desktop holds the card.
  box=$(card_box "$d/bare.png" "$d/rest.png" "$(logical_px 60)" 20%) || fail "--capture-thumb: the rest frame does not differ from the bare one"
  IFS='x+' read -r bw bh bx by <<< "$box"
  echo "card in the frame: $box, status rect ${w}x$h+$x+$y at scale $out_scale"
  [ "$bx" -le "$(logical_px $(( x + 2 )))" ] && [ $(( bx + bw )) -ge "$(logical_px $(( x + w - 2 )))" ] \
    && [ $(( bx + bw )) -le "$(logical_px $(( x + w + 24 )))" ] && [ $(( by + bh )) -le "$(logical_px $(( y + h + 24 )))" ] \
    || fail "--capture-thumb: the frame's card box $box does not hold the status rect ${w}x$h+$x+$y"

  # IPC words.
  grep -q '^error: no thumbnail$' "$d/none-reply.txt" || fail "--capture-thumb: dismiss with nothing up answered $(cat "$d/none-reply.txt")"
  grep -q 'unknown thumbnail action "bogus"' "$d/bogus-reply.txt" || fail "--capture-thumb: an unknown action answered $(cat "$d/bogus-reply.txt")"
  expect_jq "$d/menu-ipc.json" '.thumbnail.menu.open and ([.thumbnail.menu.rows[].id] == ["edit", "copy", "copyText", "pin", "folder", "delete", "close"])' \
    "--capture-thumb: thumbnail menu did not open the shot's rows" .thumbnail.menu
  expect_jq "$d/dismissed.json" '.thumbnail.shown == false' "--capture-thumb: thumbnail dismiss left it up"

  # The slide: some frame part way in from the right.
  rest_x=$bx
  for f in "$d"/slide-*.png; do
    box=$(card_box "$d/bare.png" "$f" "$(logical_px 60)" 20%) || continue
    IFS='x+' read -r _ _ fx _ <<< "$box"
    echo "slide $(basename "$f"): $box"
    if [ -z "$mid" ] && [ "$fx" -ge $(( rest_x + $(logical_px 16) )) ] && [ "$fx" -le $(( $(logical_px "$logical_w") - $(logical_px 16) )) ]; then
      mid=$f
    fi
  done
  [ -n "$mid" ] || fail "--capture-thumb: no frame of the 10x slide caught the card part way in"
  echo "SMOKE_CAPTURE_THUMB_SLIDE_MID $mid"

  # Timeout and hover.
  f=$(cat "$d/timeout-ms.txt" 2>/dev/null)
  [ -n "$f" ] && [ "$f" -ge 2800 ] && [ "$f" -le 7000 ] || fail "--capture-thumb: the thumbnail left ${f:-never} ms after resting, not about 3s"
  expect_jq "$d/hover-held.json" '.thumbnail.shown and .thumbnail.held and .thumbnail.hovered and .thumbnail.leaving == null' \
    "--capture-thumb: the pointer on the card did not hold it past the timeout" .thumbnail
  expect_jq "$d/hover-gone.json" '.thumbnail.shown == false' "--capture-thumb: the thumbnail stayed after the pointer left"

  # Click and the rows.
  cat "$capture_thumb_open_log" 2>/dev/null
  f=$("$jq_bin" -r '.lastPath' "$d/click.json")
  expect_jq "$d/click-editor.json" ".editor.where == \"file\" and .editor.path == \"$f\"" "--capture-thumb: a click did not open $f in the editor" .editor
  expect_jq "$d/click-gone.json" '.thumbnail.shown == false' "--capture-thumb: the card stayed after the click opened it"
  expect_jq "$d/edit-menu.json" '[.thumbnail.menu.rows[].id] == ["edit", "copy", "copyText", "pin", "folder", "delete", "close"]' "--capture-thumb: the right click's menu" .thumbnail.menu
  "$jq_bin" -e '.thumbnail.menu.card.y + .thumbnail.menu.card.height <= .thumbnail.rect.y' "$d/edit-menu.json" > /dev/null \
    || fail "--capture-thumb: the menu does not sit over the card's top edge: $("$jq_bin" -c '.thumbnail | {rect, menu: .menu.card}' "$d/edit-menu.json")"
  f=$("$jq_bin" -r '.lastPath' "$d/edit.json")
  expect_jq "$d/edit-editor.json" ".editor.where == \"file\" and .editor.path == \"$f\"" "--capture-thumb: Edit did not open the shot in the editor" .editor
  grep -q image/png "$d/copy-types.txt" || fail "--capture-thumb: Copy did not put the picture back on the clipboard: $(cat "$d/copy-types.txt")"
  expect_jq "$d/copy-after.json" '.thumbnail.shown and .thumbnail.menu.open == false' "--capture-thumb: Copy closed the thumbnail or left its menu open"
  grep -qxF "$(dirname "$("$jq_bin" -r '.lastPath' "$d/copy.json")")" "$capture_thumb_open_log" || fail "--capture-thumb: Show in folder did not open the directory"
  f=$("$jq_bin" -r '.lastPath' "$d/delete.json")
  [ ! -e "$f" ] || fail "--capture-thumb: Delete left $f"
  f=$("$jq_bin" -r '.lastPath' "$d/close.json")
  [ -s "$f" ] || fail "--capture-thumb: Close took the file $f with it"
  for f in edit-gone folder-gone delete-gone close-gone; do
    expect_jq "$d/$f.json" '.thumbnail.shown == false' "--capture-thumb: the thumbnail stayed after $f"
  done

  # Swipes.
  expect_jq "$d/swipe-mid.json" '.thumbnail.shown and .thumbnail.swipe.x > 10 and .thumbnail.leaving == null' "--capture-thumb: 22px of fingers did not carry the card right" .thumbnail.swipe
  expect_jq "$d/swipe-back.json" '.thumbnail.shown and (.thumbnail.swipe.x | length) < 0.5 and .thumbnail.leaving == null' "--capture-thumb: a 22px swipe did not spring back" .thumbnail
  expect_jq "$d/swipe-gone.json" '.thumbnail.shown == false' "--capture-thumb: a 67px swipe right left the card up"
  [ -s "$("$jq_bin" -r '.lastPath' "$d/swipe.json")" ] || fail "--capture-thumb: a swipe right deleted the file"
  expect_jq "$d/wheel-gone.json" '.thumbnail.shown == false' "--capture-thumb: a sideways wheel notch left the card up"
  expect_jq "$d/down-mid.json" '.thumbnail.swipe.y > 20' "--capture-thumb: two fingers down did not carry the card down" .thumbnail.swipe
  expect_jq "$d/down-gone.json" '.thumbnail.shown == false' "--capture-thumb: a swipe down left the card up"
  f=$("$jq_bin" -r '.lastPath' "$d/down.json")
  [ ! -e "$f" ] || fail "--capture-thumb: a swipe down left $f"
  [ "$(cat "$d/down-clipboard.txt")" = "before the shot" ] \
    || fail "--capture-thumb: the swipe down put back '$(cat "$d/down-clipboard.txt")' rather than the text before the shot"

  # The drop.
  cat "$capture_thumb_drop_log" "$d/droptarget.txt" 2>/dev/null
  "$jq_bin" -c '.thumbnail | {dragging, leaving, held}' "$d/drag-mid.json" 2>/dev/null || true
  f=$("$jq_bin" -r '.lastPath' "$d/drag.json")
  grep -q "enter .*text/uri-list" "$capture_thumb_drop_log" || fail "--capture-thumb: the drag never offered text/uri-list to the drop target"
  grep -qF "uri file://$f" "$capture_thumb_drop_log" || fail "--capture-thumb: the drop target did not receive file://$f"
  grep -q finish "$capture_thumb_drop_log" || fail "--capture-thumb: the drop never finished"
  expect_jq "$d/drag-gone.json" '.thumbnail.shown == false' "--capture-thumb: a finished drop left the card up"

  # The recording.
  expect_jq "$d/record-stopped.json" '.active == false and .lastError == ""' "--capture-thumb: a recording of a still screen did not stop clean" .lastError
  expect_jq "$d/recording.json" '.thumbnail.picture and ([.thumbnail.menu.rows[].id] == ["play", "gif", "folder", "delete", "close"]) and (.thumbnail.path | endswith(".mp4") or endswith(".mkv") or endswith(".webm"))' \
    "--capture-thumb: the recording's thumbnail" .thumbnail
  expect_jq "$d/gif-status.json" '(.lastGifPath // "") | endswith(".gif")' "--capture-thumb: Make GIF made no GIF" .lastError
  expect_jq "$d/gif-after.json" '.thumbnail.shown and .thumbnail.kind == "recording"' "--capture-thumb: Make GIF closed the thumbnail"
  grep -qxF "$("$jq_bin" -r '.thumbnail.path' "$d/recording.json")" "$capture_thumb_open_log" || fail "--capture-thumb: Play did not reach the player"

  # The second shot.
  f=$("$jq_bin" -r '.thumbnail.path' "$d/first.json")
  expect_jq "$d/second.json" ".thumbnail.path != \"$f\"" "--capture-thumb: the second shot kept the first's thumbnail"
  "$jq_bin" -e "$layers_jq"'layer("formalshell:capture-thumb") | length == 1' "$d/second-layers.json" > /dev/null \
    || fail "--capture-thumb: two shots left more than one thumbnail layer"
  [ -s "$f" ] || fail "--capture-thumb: the second shot took the first's file"
  echo "SMOKE_CAPTURE_THUMB place ${w}x$h+$x+$y, timeout $(cat "$d/timeout-ms.txt")ms, slide mid $(basename "$mid")"
}
