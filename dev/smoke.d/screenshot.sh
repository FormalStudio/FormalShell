# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --screenshot drives the `screenshot` IPC target's own routes, with no
# pointer or key. First the open/cancel round trip: `screenshot open ""`
# freezes the outputs and maps the overlay (`formalshell:capture` in the
# compositor's layers, capturing:true), and `screenshot cancel` has to take
# it down and settle to capturing:false / lastCancelled:true / empty
# lastError with no file written. Then the full capture in the same
# session: `screenshot full` replies at once with the destination path
# while the grim/wl-copy pipeline it starts runs on, and wl-paste's own
# type list is what proves the copy half landed. The shot raises its
# thumbnail rather than a toast (--capture-thumb drives it).
#
# No screenshot.directory in the settings fixture on purpose: the capture
# landing under the isolated HOME's Pictures/Screenshots is what proves the
# documented default resolves. The overlay on a real pointer is --capture's.
leg_screenshot_flag="--screenshot"
leg_screenshot_order=205
leg_screenshot_compositors="hyprland shoji"
leg_screenshot_claims="screen=shared"
leg_screenshot_needs="wl-paste file jq"

screenshot_reply_path="$shot_dir/screenshot-reply.txt"
screenshot_status_path="$shot_dir/screenshot-status.json"
screenshot_types_path="$shot_dir/screenshot-types.txt"
screenshot_open_reply_path="$shot_dir/screenshot-open-reply.txt"
screenshot_open_status_path="$shot_dir/screenshot-open-status.json"
screenshot_cancel_reply_path="$shot_dir/screenshot-cancel-reply.txt"
screenshot_cancelled_status_path="$shot_dir/screenshot-cancelled-status.json"
screenshot_layers_before_path="$shot_dir/screenshot-layers-open.json"
screenshot_layers_after_path="$shot_dir/screenshot-layers-cancelled.json"
screenshot_thumb_path="$shot_dir/screenshot-thumb.json"

leg_screenshot_timing() {
  leg_timing 45
}

leg_screenshot_drive() {
  local script="$shot_dir/screenshot-drive.sh"
  write_script "$script" <<EOF
#!/usr/bin/env bash
$ipc call screenshot open "" > "$screenshot_open_reply_path" 2>&1
until_jq 10 "$screenshot_open_status_path" '.overlay.open == true' call screenshot status
sleep 0.5
"$wmctl_bin" -j layers > "$screenshot_layers_before_path" 2>&1
$ipc call screenshot cancel > "$screenshot_cancel_reply_path" 2>&1
sleep 1
"$wmctl_bin" -j layers > "$screenshot_layers_after_path" 2>&1
$ipc call screenshot status > "$screenshot_cancelled_status_path" 2>&1
$ipc call screenshot full > "$screenshot_reply_path" 2>&1
for _ in \$(seq 1 20); do
  $ipc call screenshot status > "$screenshot_status_path" 2>&1
  if "$jq_bin" -e '.capturing == false' "$screenshot_status_path" > /dev/null 2>&1; then
    break
  fi
  sleep 0.5
done
"$wl_paste_bin" --list-types > "$screenshot_types_path" 2>&1
until_jq 10 "$screenshot_thumb_path" '.thumbnail.shown and .thumbnail.path == .lastPath' call screenshot status
EOF
  wm_exec_once "bash $script"
}

leg_screenshot_assert() {
  local screenshot_open_file screenshot_file
  if [ ! -s "$screenshot_open_reply_path" ]; then
    fail "no screenshot open IPC reply produced"
  fi
  cat "$screenshot_open_reply_path"
  screenshot_open_file=$(head -n1 "$screenshot_open_reply_path" | tr -d '\r')
  case "$screenshot_open_file" in
    error*|"") fail "screenshot open replied with an error: $(cat "$screenshot_open_reply_path")" ;;
  esac
  "$jq_bin" -e "$layers_jq"'layer("formalshell:capture") | length >= 1' "$screenshot_layers_before_path" > /dev/null \
    || fail "no formalshell:capture layer while the overlay was open"
  expect_jq "$screenshot_open_status_path" '.capturing == true and .overlay.open == true' "status did not report the open overlay"
  if ! grep -q '^ok$' "$screenshot_cancel_reply_path"; then
    fail "screenshot cancel did not return ok. Got: $(cat "$screenshot_cancel_reply_path" 2>/dev/null)"
  fi
  "$jq_bin" -e "$layers_jq"'layer("formalshell:capture") | length == 0' "$screenshot_layers_after_path" > /dev/null \
    || fail "the overlay's layer outlived its cancel"
  if [ ! -s "$screenshot_cancelled_status_path" ]; then
    fail "no post-cancel screenshot status produced"
  fi
  cat "$screenshot_cancelled_status_path"
  expect_jq "$screenshot_cancelled_status_path" '.capturing == false and .lastCancelled == true and .lastError == ""' \
    "post-cancel status did not settle to a clean cancel"
  if [ -e "$screenshot_open_file" ]; then
    fail "the cancelled overlay still wrote a file: $screenshot_open_file"
  fi
  echo "SMOKE_SCREENSHOT_CANCEL overlay open to cancelled clean, its layer gone, no file at $screenshot_open_file"

  if [ ! -s "$screenshot_reply_path" ]; then
    fail "no screenshot IPC reply produced"
  fi
  cat "$screenshot_reply_path"
  screenshot_file=$(head -n1 "$screenshot_reply_path" | tr -d '\r')
  case "$screenshot_file" in
    error*|"") fail "screenshot full replied with an error: $(cat "$screenshot_reply_path")" ;;
  esac
  if [ ! -f "$screenshot_file" ]; then
    fail "screenshot reply path does not exist: $screenshot_file"
  fi
  if ! "$file_bin" "$screenshot_file" | grep -q "PNG image data"; then
    fail "screenshot file is not a valid PNG, file(1) says: $("$file_bin" -b "$screenshot_file")"
  fi
  echo "SMOKE_SCREENSHOT $screenshot_file ($("$file_bin" -b "$screenshot_file"))"
  if [ ! -s "$screenshot_status_path" ]; then
    fail "no screenshot status produced"
  fi
  cat "$screenshot_status_path"
  expect_jq "$screenshot_status_path" '.capturing == false and .lastError == ""' "screenshot status did not settle clean"
  expect_jq "$screenshot_status_path" ".lastPath == \"$screenshot_file\"" "screenshot status lastPath does not match the reply path ($screenshot_file)" .lastPath
  if [ -s "$screenshot_types_path" ] && grep -q "image/png" "$screenshot_types_path"; then
    cat "$screenshot_types_path"
  else
    fail "wl-paste --list-types did not offer image/png after the capture: $(cat "$screenshot_types_path" 2>/dev/null)"
  fi
  expect_jq "$screenshot_thumb_path" '.thumbnail.shown and .thumbnail.kind == "shot"' "the shot raised no thumbnail" .thumbnail
}
