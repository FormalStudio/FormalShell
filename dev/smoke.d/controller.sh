# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --controller: the controller cell and panel over the pads `dev/uhid-pad.py`
# plays on /dev/uhid, each bound by the kernel's own driver, so discovery,
# the lights and the outputs all reach it: a USB DualSense under
# hid-playstation (event nodes, hidraw, LEDs and the battery supply), then
# an Xbox Wireless Controller on Bluetooth under hid-microsoft or
# hid-generic (one event node and hidraw).
#
# With no pad, `controller status` lists none and the bar has no cell. The
# stub coming up lists one DualSense with motion, touchpad and hidraw, its
# battery off UPower at the stub's 75% (charging) and the cell in `bar
# room`. The panel open: `caps` with rumble and DualSense hidraw writes; at
# rest photographed and read by the shared panel-language check, then
# `controller orbit` turning the camera round the still pad: behind it,
# straight on its back, three-quarter on its back, top-down and from below,
# each photographed and read by `dev/pad-views.py`, which crops the model to
# `model-<view>.png` and fails unless the face views carry the buttons'
# coloured symbols and every back view under a twentieth of them, its
# brightest tenth darker than nine tenths of the front's and unlike the
# front over a quarter of the model's box; an orbit with the panel closed
# is refused. Ride `--light` for the light ones. The stub's left stick
# sweeping a circle for 2s the panel commits at least 20 frames, and the
# stick, a held Cross, R2 at 60%, a finger and a gyro turn read back live
# off `controller status`, a frame taken mid-input. Then `controller set`:
# Manual lights in red at full brightness with players 1 and 5 reaching the
# stub's log as the driver's lightbar and player bits, the mute light on in
# our own report; grip rumble 0.5 as the driver's motor bytes; the right
# trigger's Weapon and the left's Resistance as their mode bytes (0x25 and
# 0x21), with the pad reporting both running. Closing the panel puts both
# motors and both triggers back (motors 0, mode 0x05) and the panel commits
# nothing in 3s.
#
# The DualSense gone and the Xbox pad up: one pad of kind `xbox` with
# hidraw and no motion, the panel open with rumble over its hidraw report,
# its model photographed from the front, the back and above and read by
# `dev/pad-views.py` into `xbox-model-<view>.png`, the left stick, a held A, Up and RT at
# 60% read back live with a frame taken mid-input, and a grip rumble
# reaching the stub as report 3.
#
# `view` prints the triangles and the time of the last frame drawn
# mid-input and of the last that drew the whole pad, and the sweep's and the
# gyro turn's commits their median render_us and frame_cpu_us apart from the
# rest of the panel's.
leg_controller_flag="--controller"
leg_controller_order=177
leg_controller_needs="jq python3 pil grim"
leg_controller_claims="controller bar.layout.right panel=shared"
leg_controller_vm_only="it creates a DualSense on /dev/uhid with sudo, which only root can open"

controller_dir="$shot_dir/controller"
controller_fifo="$controller_dir/control"
controller_log="$controller_dir/output.jsonl"
controller_stub_status="$controller_dir/stub.json"
controller_commits="$controller_dir/commits.txt"
controller_xbox_dir="$controller_dir/xbox"
controller_xbox_fifo="$controller_xbox_dir/control"
controller_xbox_log="$controller_xbox_dir/output.jsonl"
controller_xbox_status="$controller_xbox_dir/stub.json"

leg_controller_timing() {
  leg_timing 130
}

leg_controller_fixture() {
  mkdir -p "$controller_xbox_dir"
  settings_pin '.bar.layout.right = ["controller", "bell", "battery", "audio", "network"]'
}

leg_controller_drive() {
  local script="$shot_dir/controller-drive.sh"
  write_script "$script" <<EOF
#!/usr/bin/env bash
d="$controller_dir"
# A FIFO's open blocks while nothing reads it, so a stub that died costs
# 2s a command rather than the session.
pad() { timeout 2 sh -c 'echo "\$1" > "\$2"' sh "\$*" "$controller_fifo"; }
commits() { grep -c '^commit surface=panel ' "$shell_log_path"; }
call controller status > "\$d/none.json" 2>&1
call bar room > "\$d/room-none.json" 2>&1
sudo -n "$python3_bin" "$PWD/dev/uhid-pad.py" --pad dualsense --control "$controller_fifo" --log "$controller_log" \\
  --status "$controller_stub_status" > "\$d/stub.out" 2>&1 &
until_jq 20 "\$d/stub-ready.json" '.ok == true' cat "$controller_stub_status"
pad battery 75 1
# UPower reads a supply when it appears and then on a slow poll, and
# hid-playstation sends no uevent for a level that moved.
found() { sudo -n udevadm trigger --action=change --subsystem-match=power_supply > /dev/null 2>&1; call controller status; }
until_jq 20 "\$d/found.json" '.pads | length == 1 and .[0].battery.level == 75' found
call bar room > "\$d/room.json" 2>&1
"$grim_bin" "\$d/bar.png" > /dev/null 2>&1
call panel open controller > /dev/null 2>&1
until_jq 10 "\$d/open.json" '.caps != null and .live != null' call controller status
until_settled
"$grim_bin" "\$d/rest.png" > /dev/null 2>&1
call debug dump > "\$d/rest-dump.json" 2>&1
# view <file prefix> <name> <yaw> <pitch>
view() {
  echo "\$2: \$(call controller orbit "\$3" "\$4" 2>&1)" >> "\$d/orbit.txt"
  until_settled
  "$grim_bin" "\$1view-\$2.png" > /dev/null 2>&1
}
view "\$d/" rear 180 52
view "\$d/" back 0 -84
view "\$d/" back34 140 -35
view "\$d/" top 0 86
view "\$d/" below 20 -50
view "\$d/" front 0 58
c0=\$(commits)
n0=\$(wc -l < "$shell_log_path")
pad sweep 2
sleep 2
c1=\$(commits)
n1=\$(wc -l < "$shell_log_path")
echo "\$n0 \$n1" > "\$d/sweep-lines.txt"
pad stick l 0.5 -0.5
pad press cross
pad trigger r 0.6
pad touch 0 0.3 0.5
n2=\$(wc -l < "$shell_log_path")
pad gyro 0 90 0
sleep 0.6
call controller status > "\$d/live.json" 2>&1
"$grim_bin" "\$d/live.png" > /dev/null 2>&1
sleep 1
echo "\$n2 \$(wc -l < "$shell_log_path")" > "\$d/turn-lines.txt"
pad rest
pad lift 0
until_jq 10 "\$d/rested.json" '.live.moving == false' call controller status
for kv in "lights manual" "color ff0000" "brightness 255" "players 15" "mic on" "rumble-left 0.5" "rumble-right 0.5" \\
  "trigger-right weapon" "trigger-left resistance"; do
  echo "\$kv: \$(call controller set \$kv 2>&1)" >> "\$d/set.txt"
done
until_jq 10 "\$d/outputs.json" '.live.triggerEffects == [1, 2]' call controller status || true
"$grim_bin" "\$d/manual.png" > /dev/null 2>&1
echo "panel-open: \$(call controller set rumble-left 0 2>&1)" >> "\$d/set.txt"
call panel close > /dev/null 2>&1
sleep 1
c2=\$(commits)
sleep 3
c3=\$(commits)
echo "\$c0 \$c1 \$c2 \$c3" > "$controller_commits"
echo "closed: \$(call controller set rumble-left 0.5 2>&1)" >> "\$d/set.txt"
echo "closed: \$(call controller orbit 0 58 2>&1)" >> "\$d/orbit.txt"
call controller status > "\$d/closed.json" 2>&1
pad quit

x="$controller_xbox_dir"
xpad() { timeout 2 sh -c 'echo "\$1" > "\$2"' sh "\$*" "$controller_xbox_fifo"; }
until_jq 10 "\$x/gone.json" '.pads == []' call controller status
sudo -n "$python3_bin" "$PWD/dev/uhid-pad.py" --pad xbox --control "$controller_xbox_fifo" --log "$controller_xbox_log" \\
  --status "$controller_xbox_status" > "\$x/stub.out" 2>&1 &
until_jq 20 "\$x/stub-ready.json" '.ok == true' cat "$controller_xbox_status"
until_jq 20 "\$x/found.json" '.pads | length == 1' call controller status
call panel open controller > /dev/null 2>&1
until_jq 10 "\$x/open.json" '.caps != null and .live != null' call controller status
view "\$x/xbox-" back 0 -84
view "\$x/xbox-" top 0 86
view "\$x/xbox-" front 0 58
xpad stick l 0.5 -0.5
xpad press a
xpad press up
xpad trigger r 0.6
sleep 0.6
call controller status > "\$x/live.json" 2>&1
"$grim_bin" "\$x/xbox-live.png" > /dev/null 2>&1
xpad rest
echo "xbox: \$(call controller set rumble-left 0.5 2>&1)" >> "\$x/set.txt"
sleep 0.5
call panel close > /dev/null 2>&1
xpad quit
EOF
  add_cleanup "timeout 2 sh -c 'echo quit > $controller_fifo' 2>/dev/null || true"
  add_cleanup "timeout 2 sh -c 'echo quit > $controller_xbox_fifo' 2>/dev/null || true"
  wm_exec_once "bash $script"
}

# The last output report in the stub's log whose jq claim $1 holds.
controller_report() {
  "$jq_bin" -sc "[.[] | select($1)] | last // empty" "$controller_log" 2>/dev/null
}

leg_controller_assert() {
  local d="$controller_dir" c0 c1 c2 c3 r
  expect_jq "$d/none.json" '.pads == []' "controller: a pad was listed before the stub ran"
  "$jq_bin" -e '[.[0].cells[] | select(.name == "controller")] | length == 0' "$d/room-none.json" > /dev/null \
    || fail "controller: the bar showed a controller cell with no pad"
  expect_jq "$d/stub-ready.json" '.ok == true' "controller: the UHID DualSense never came up" "$(cat "$d/stub.out" 2>/dev/null)"
  expect_jq "$d/found.json" '.pads | length == 1' "controller: the stub's pad was never listed"
  expect_jq "$d/found.json" '.pads[0] | .kind == "dualsense" and .motion and .touchpad and .hidraw != null and .leds.lightbar and .leds.players == 5' \
    "controller: the pad's nodes are not all found"
  expect_jq "$d/found.json" '.pads[0].battery.level == 75' "controller: no 75% battery off UPower"
  "$jq_bin" -e '[.[0].cells[] | select(.name == "controller")] | length == 1' "$d/room.json" > /dev/null \
    || fail "controller: no controller cell in the bar with a pad connected: $(cat "$d/room.json")"
  expect_jq "$d/open.json" '.caps.rumble and .caps.dualsenseHid' "controller: the open panel has no rumble or hidraw writes"
  [ -f "$d/rest.png" ] || fail "controller: no rest screenshot"
  local rest header=no space=rowInset
  rest=$("$jq_bin" -c '.panel.rest' "$d/rest-dump.json" 2>/dev/null)
  [ -n "$rest" ] && [ "$rest" != null ] || fail "controller: no panel rest rect in the dump"
  if [ "$("$jq_bin" -r '.panel.header' "$d/rest-dump.json")" = true ]; then
    header=yes space=inset
  fi
  panel_language_assert controller "$d/rest.png" "$rest" "$header" "$d/rest-dump.json" "$space"
  panel_language_verdict

  cat "$d/orbit.txt"
  [ "$(grep -c ': ok$' "$d/orbit.txt")" -eq 9 ] || fail "controller: an orbit with the panel open did not answer ok"
  grep -q '^closed: error: orbit needs the controller panel open$' "$d/orbit.txt" || fail "controller: an orbit with the panel closed was not refused"
  local views=() v
  for v in front rear back back34 top below; do
    [ -f "$d/view-$v.png" ] || fail "controller: no $v view screenshot"
    views+=("$v=$d/view-$v.png")
  done
  "$python3_bin" "$script_dir/pad-views.py" "$d" "${views[@]}" || fail "controller: the model's face and back do not read apart"

  read -r c0 c1 c2 c3 < "$controller_commits"
  echo "panel commits: sweeping $((c1 - c0)) in 2s, closed $((c3 - c2)) in 3s"
  [ $((c1 - c0)) -ge 20 ] || fail "controller: the sweeping stick should commit the panel every frame, got $((c1 - c0)) in 2s"
  [ $((c3 - c2)) -eq 0 ] || fail "controller: the closed panel committed $((c3 - c2)) frames in 3s"

  expect_jq "$d/live.json" '.live.sticks[0][0] > 0.4 and .live.sticks[0][1] < -0.4' "controller: the left stick did not read (0.5, -0.5)"
  expect_jq "$d/live.json" '.live.pressed | index("Cross") != null' "controller: Cross did not read pressed"
  expect_jq "$d/live.json" '.live.triggers[1] > 0.55 and .live.triggers[1] < 0.65' "controller: R2 did not read 60%"
  expect_jq "$d/live.json" '[.live.touches[] | select(. != null)] | length == 1' "controller: the finger on the touchpad did not read"
  expect_jq "$d/live.json" '.live.gyro[1] > 80 and .live.gyro[1] < 100' "controller: the gyro did not read 90 deg/s"
  expect_jq "$d/rested.json" '.live.moving == false' "controller: the pad at rest still reads as moving"

  cat "$d/set.txt"
  [ "$(grep -c ': ok$' "$d/set.txt")" -eq 10 ] || fail "controller: a set call did not answer ok"
  grep -q '^closed: error: rumble needs the controller panel open$' "$d/set.txt" || fail "controller: rumble with the panel closed was not refused"
  r=$(controller_report '.lightbar == [255,0,0]')
  [ -n "$r" ] || fail "controller: the stub never saw the red lightbar: $("$jq_bin" -c '{lightsError, leds: .pads[0].leds}' "$d/outputs.json" 2>&1)"
  r=$(controller_report '.player_leds != null and (.player_leds % 32) == 17')
  [ -n "$r" ] || fail "controller: the stub never saw players 1 and 5 lit"
  r=$(controller_report '.mute_button_led == 1')
  [ -n "$r" ] || fail "controller: the stub never saw the mute light on"
  r=$(controller_report '.motor_left >= 100 and .motor_right >= 100')
  [ -n "$r" ] || fail "controller: the stub never saw both grip motors running"
  r=$(controller_report '.right_trigger[0] == 37')
  [ -n "$r" ] || fail "controller: the stub never saw the right trigger's Weapon"
  r=$(controller_report '.left_trigger[0] == 33')
  [ -n "$r" ] || fail "controller: the stub never saw the left trigger's Resistance"
  expect_jq "$d/outputs.json" '.live.triggerEffects == [1, 2]' "controller: the pad did not report both effects running"
  r=$("$jq_bin" -sc 'last(.[] | select(.motor_left != null)) | [.motor_left, .motor_right]' "$controller_log" 2>/dev/null)
  [ "$r" = "[0,0]" ] || fail "controller: the motors were left running after close: $r"
  r=$("$jq_bin" -sc 'last(.[] | select(.right_trigger != null and (.valid_flag0 % 8) >= 4)) | [.right_trigger[0], .left_trigger[0]]' "$controller_log" 2>/dev/null)
  [ "$r" = "[5,5]" ] || fail "controller: the triggers were not put back after close: $r"
  expect_jq "$d/closed.json" '.caps == null' "controller: the outputs stayed open after close"

  local x="$controller_xbox_dir" xviews=()
  expect_jq "$x/gone.json" '.pads == []' "controller: the DualSense stayed listed after its stub quit"
  expect_jq "$x/stub-ready.json" '.ok == true' "controller: the UHID Xbox pad never came up" "$(cat "$x/stub.out" 2>/dev/null)"
  echo "xbox pad bound by $("$jq_bin" -r '.driver' "$x/stub-ready.json")"
  expect_jq "$x/found.json" '.pads | length == 1 and .[0].kind == "xbox" and .[0].hidraw != null and (.[0].motion | not) and (.[0].touchpad | not)' \
    "controller: the Xbox pad's nodes are not found as an Xbox pad's"
  expect_jq "$x/open.json" '.caps.rumble and .caps.xboxHid' "controller: the open panel has no rumble over the Xbox pad's hidraw"
  for v in front back top; do
    [ -f "$x/xbox-view-$v.png" ] || fail "controller: no $v view screenshot of the Xbox pad"
    xviews+=("$v=$x/xbox-view-$v.png")
  done
  "$python3_bin" "$script_dir/pad-views.py" "$x" --prefix xbox- "${xviews[@]}" || fail "controller: the Xbox model's face and back do not read apart"
  expect_jq "$x/live.json" '.live.sticks[0][0] > 0.4 and .live.sticks[0][1] < -0.4' "controller: the Xbox pad's left stick did not read (0.5, -0.5)"
  expect_jq "$x/live.json" '(.live.pressed | index("A") != null) and (.live.pressed | index("Up") != null)' "controller: A and Up did not read pressed on the Xbox pad"
  expect_jq "$x/live.json" '.live.triggers[1] > 0.55 and .live.triggers[1] < 0.65' "controller: RT did not read 60%"
  cat "$x/set.txt"
  grep -q '^xbox: ok$' "$x/set.txt" || fail "controller: rumble on the Xbox pad did not answer ok"
  r=$("$jq_bin" -sc '[.[] | select(.report_id == 3 and .motor_left >= 40)] | last // empty' "$controller_xbox_log" 2>/dev/null)
  [ -n "$r" ] || fail "controller: the Xbox stub never saw the left grip motor running: $(tail -3 "$controller_xbox_log" 2>/dev/null)"
  [ -f "$x/xbox-live.png" ] || fail "controller: no live screenshot of the Xbox pad"

  local n0 n1 span
  "$jq_bin" -r '"view: \(.view.triangles) triangles in \(.view.buildUs) us, the whole pad \(.view.wholeTriangles) in \(.view.wholeUs) us"' "$d/live.json"
  for span in sweep turn; do
    read -r n0 n1 < "$d/$span-lines.txt"
    for v in render_us frame_cpu_us; do
      sed -n "$((n0 + 1)),${n1}p" "$shell_log_path" | grep '^commit surface=panel ' | sed -n "s/.* $v=\\([0-9]*\\).*/\\1/p" | sort -n \
        | awk -v name="$span $v" '{ v[NR] = $1 } END { if (NR) printf "%s: median %d, worst %d over %d commits\n", name, v[int((NR + 1) / 2)], v[NR], NR }'
    done
  done
  grep '^commit surface=panel ' "$shell_log_path" | sed -n 's/.*render_us=\([0-9]*\).*/\1/p' | sort -n \
    | awk '{ v[NR] = $1 } END { if (NR) printf "panel render_us: median %d, worst %d over %d commits\n", v[int((NR + 1) / 2)], v[NR], NR }'
  for f in bar rest live manual; do
    [ -f "$d/$f.png" ] || fail "controller: no $f screenshot"
  done
  echo "SMOKE_CONTROLLER_BAR $d/bar.png"
  echo "SMOKE_CONTROLLER_REST $d/rest.png"
  echo "SMOKE_CONTROLLER_LIVE $d/live.png"
  echo "SMOKE_CONTROLLER_MANUAL $d/manual.png"
  for v in front rear back back34 top below; do
    echo "SMOKE_CONTROLLER_VIEW_${v^^} $d/view-$v.png"
    echo "SMOKE_CONTROLLER_MODEL_${v^^} $d/model-$v.png"
  done
  echo "SMOKE_CONTROLLER_XBOX_LIVE $x/xbox-live.png"
  for v in front back top; do
    echo "SMOKE_CONTROLLER_XBOX_VIEW_${v^^} $x/xbox-view-$v.png"
    echo "SMOKE_CONTROLLER_XBOX_MODEL_${v^^} $x/xbox-model-$v.png"
  done
}
