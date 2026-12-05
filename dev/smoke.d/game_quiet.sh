# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --game-quiet: a game having the screen (`services/game.rs`), over a foot
# window of app id `steam_app_1` titled Smoke Game, focused and made
# fullscreen, with a 10s screensaver timeout and caffeinate's toggle off.
# `game status` reads it playing; a normal notify-send lands in the
# centre's pending tier with no toast while a critical one toasts (read off
# `debug dump`'s `toasts` tiers); `caffeinate status` holds the inhibitor
# with the game named as its holder. Fullscreen unset, the game is not
# playing, the holder is gone and a normal notify-send toasts again.
#
# Activity under the game: dev/fspec-activity-stub.py plays a rollback
# running with no measure (the ring that turns every frame) on the
# session's real `$XDG_RUNTIME_DIR/fspec/activity`. With the game
# fullscreen the group is in `activity status` with no card (`toasts`
# empty, `debug dump`'s `toastCards` empty and no toast in the popup tier)
# and the toast surface commits nothing for 3s; fullscreen unset, the card
# is up in both, and the rollback failing then is dismissed.
#
# Then `SimulateUserActivity` on the shell's org.freedesktop.ScreenSaver,
# once: the inhibitor held with a `user activity` holder, the session not
# idle past the timeout, the holder gone 60s after the call, and the
# seconds from that release to the screensaver firing printed, which says
# whether the idle timer counted through the hold or started again.
leg_game_quiet_flag="--game-quiet"
leg_game_quiet_order=234
leg_game_quiet_compositors="hyprland shoji"
leg_game_quiet_claims="screen=shared toasts=shared fspec caffeinate screensaver.timeoutSeconds=10"
leg_game_quiet_needs="jq python3 foot notify-send"

gq() { echo "$shot_dir/game-quiet-$1"; }

leg_game_quiet_fixture() {
  settings_pin '.screensaver.timeoutSeconds = 10'
}

leg_game_quiet_timing() {
  leg_timing 130
}

leg_game_quiet_drive() {
  local script="$shot_dir/game-quiet-drive.sh" stub="$script_dir/fspec-activity-stub.py"
  write_script "$script" <<EOF
#!/usr/bin/env bash
m="$(gq act)"
dir="\${XDG_RUNTIME_DIR:-/run/user/\$(id -u)}/fspec/activity"
for _ in \$(seq 100); do
  call activity status 2>/dev/null | jq -e '.fspec.watching' > /dev/null 2>&1 && break
  sleep 0.1
done
spawn_foot steam_app_1 "" "Smoke Game"
until_window steam_app_1 10
sleep 0.5
"\$wmctl_bin" dispatch "hl.dsp.window.fullscreen({ mode = 'fullscreen', action = 'set' })" > /dev/null 2>&1
until_jq 5 "$(gq game-on.json)" '.playing' call game status
# The inhibitor follows the surface's first commit by a second.
until_jq 4 "$(gq caffeinate-on.json)" '.inhibiting' call caffeinate status
"\$notify_send_bin" -u normal 'Quiet arrival' 'While a game has the screen'
"\$notify_send_bin" -u critical 'Critical arrival' 'Toasts over the game'
sleep 1.5
status notifications "$(gq notifications-on.json)"
call debug dump > "$(gq dump-on.json)" 2>&1
shoot "$(gq playing.png)"
call notifications dismissAll > /dev/null 2>&1
sleep 1.5
"$python3_bin" "$stub" "\$dir" smoke-game die "\$m" 2>> "\$m-drive.log" &
until_jq 5 "$(gq activity-on.json)" '.groups | any(.source == "fspec:rollback:smoke")' call activity status
sleep 0.5
c0=\$(grep -c '^commit surface=toasts ' "$shell_log_path")
sleep 3
c1=\$(grep -c '^commit surface=toasts ' "$shell_log_path")
echo "\$((c1 - c0))" > "$(gq activity-commits.txt)"
status activity "$(gq activity-held.json)"
call debug dump > "$(gq dump-activity-on.json)" 2>&1
shoot "$(gq playing-activity.png)"
"\$wmctl_bin" dispatch "hl.dsp.window.fullscreen({ mode = 'fullscreen', action = 'unset' })" > /dev/null 2>&1
until_jq 5 "$(gq game-off.json)" '.playing == false' call game status
until_jq 5 "$(gq activity-off.json)" '.toasts == ["fspec:rollback:smoke"]' call activity status
sleep 1
call debug dump > "$(gq dump-activity-off.json)" 2>&1
shoot "$(gq after-activity.png)"
touch "\$m.go1"
until_jq 5 "$(gq activity-failed.json)" '.groups | any(.source == "fspec:rollback:smoke" and .state == "failed")' call activity status
call activity dismiss fspec:rollback:smoke > /dev/null 2>&1
sleep 1
status caffeinate "$(gq caffeinate-off.json)"
"\$notify_send_bin" -u normal 'After the game' 'Toasts again'
sleep 1.5
call debug dump > "$(gq dump-off.json)" 2>&1
shoot "$(gq after.png)"
call notifications dismissAll > /dev/null 2>&1
busctl --user call org.freedesktop.ScreenSaver /org/freedesktop/ScreenSaver org.freedesktop.ScreenSaver \
  SimulateUserActivity > "$(gq simulate.txt)" 2>&1
called=\$(date +%s.%N)
until_jq 4 "$(gq caffeinate-activity.json)" '.inhibiting' call caffeinate status
sleep 12
status screensaver "$(gq screensaver-held.json)"
until_jq 60 "$(gq caffeinate-released.json)" '.holders == [] and .inhibiting == false' call caffeinate status
released=\$(date +%s.%N)
until_jq 25 "$(gq screensaver-idle.json)" '.isIdle == true' call screensaver status
idle=\$(date +%s.%N)
echo "\$called \$released \$idle" > "$(gq times.txt)"
call screensaver stop > /dev/null 2>&1
pkill -f -- "--app-id=steam_app_1 " || true
EOF
  add_cleanup "pkill -f -- '--app-id=steam_app_1 ' || true"
  add_cleanup "pkill -f -- ' smoke-game die ' || true"
  wm_exec_once "bash $script"
}

leg_game_quiet_assert() {
  local f
  for f in game-on.json caffeinate-on.json notifications-on.json dump-on.json activity-on.json activity-commits.txt \
    activity-held.json dump-activity-on.json game-off.json activity-off.json dump-activity-off.json caffeinate-off.json \
    dump-off.json caffeinate-activity.json screensaver-held.json caffeinate-released.json screensaver-idle.json times.txt; do
    [ -s "$(gq "$f")" ] || fail "game-quiet: $(gq "$f") missing or empty"
  done
  echo "SMOKE_GAME_QUIET_PLAYING $(gq playing.png)"
  echo "SMOKE_GAME_QUIET_AFTER $(gq after.png)"
  echo "SMOKE_GAME_QUIET_ACTIVITY_HELD $(gq playing-activity.png)"
  echo "SMOKE_GAME_QUIET_ACTIVITY_BACK $(gq after-activity.png)"
  "$jq_bin" -e '.playing and .appId == "steam_app_1" and .title == "Smoke Game" and .output != ""' "$(gq game-on.json)" > /dev/null \
    || fail "game-quiet: game status does not read the fullscreen game: $(cat "$(gq game-on.json)")"
  "$jq_bin" -e '.inhibiting and .holders[0] == {"app": "Smoke Game", "reason": "game", "sender": ""}' "$(gq caffeinate-on.json)" > /dev/null \
    || fail "game-quiet: the inhibitor is not held for the game: $(cat "$(gq caffeinate-on.json)")"
  local tiers='[.toasts[] | select(.summary == $s) | .tier]'
  "$jq_bin" -e --arg s 'Quiet arrival' "$tiers == [\"pending\"]" "$(gq dump-on.json)" > /dev/null \
    || fail "game-quiet: a normal arrival under the game is not pending alone: $("$jq_bin" -c '.toasts' "$(gq dump-on.json)")"
  "$jq_bin" -e --arg s 'Critical arrival' "$tiers == [\"popup\"]" "$(gq dump-on.json)" > /dev/null \
    || fail "game-quiet: the critical arrival did not toast over the game: $("$jq_bin" -c '.toasts' "$(gq dump-on.json)")"
  echo "SMOKE_GAME_QUIET_TOASTS the normal arrival went to pending, the critical one toasted"
  "$jq_bin" -e '.toasts == [] and (.groups | any(.source == "fspec:rollback:smoke" and .state == "running"))' "$(gq activity-held.json)" > /dev/null \
    || fail "game-quiet: the running rollback is not held without a card under the game: $("$jq_bin" -c '{toasts, groups: [.groups[].source]}' "$(gq activity-held.json)")"
  "$jq_bin" -e '.toastCards == [] and ([.toasts[] | select(.tier == "popup")] == [])' "$(gq dump-activity-on.json)" > /dev/null \
    || fail "game-quiet: a toast card is up over the game: $("$jq_bin" -c '{toastCards, toasts}' "$(gq dump-activity-on.json)")"
  local commits
  commits=$(cat "$(gq activity-commits.txt)")
  [ "$commits" = 0 ] || fail "game-quiet: the toast surface committed $commits frames in 3s over the game"
  echo "SMOKE_GAME_QUIET_ACTIVITY the running rollback held no card and the toast surface committed nothing in 3s"
  "$jq_bin" -e '.playing == false' "$(gq game-off.json)" > /dev/null || fail "game-quiet: the game still has the screen windowed"
  "$jq_bin" -e '.toasts == ["fspec:rollback:smoke"]' "$(gq activity-off.json)" > /dev/null \
    || fail "game-quiet: the rollback's card did not come back after the game: $("$jq_bin" -c '.toasts' "$(gq activity-off.json)")"
  "$jq_bin" -e '[.toastCards[].key] == ["activity:fspec:rollback:smoke"]' "$(gq dump-activity-off.json)" > /dev/null \
    || fail "game-quiet: the stack does not draw the rollback's card after the game: $("$jq_bin" -c '.toastCards' "$(gq dump-activity-off.json)")"
  "$jq_bin" -e '.holders == [] and .inhibiting == false' "$(gq caffeinate-off.json)" > /dev/null \
    || fail "game-quiet: the game's holder outlived fullscreen: $(cat "$(gq caffeinate-off.json)")"
  "$jq_bin" -e --arg s 'After the game' "$tiers == [\"popup\"]" "$(gq dump-off.json)" > /dev/null \
    || fail "game-quiet: a normal arrival after the game did not toast: $("$jq_bin" -c '.toasts' "$(gq dump-off.json)")"
  [ ! -s "$(gq simulate.txt)" ] \
    || fail "game-quiet: SimulateUserActivity failed: $(cat "$(gq simulate.txt)")"
  "$jq_bin" -e '.inhibiting and [.holders[].reason] == ["user activity"]' "$(gq caffeinate-activity.json)" > /dev/null \
    || fail "game-quiet: SimulateUserActivity did not hold the inhibitor: $(cat "$(gq caffeinate-activity.json)")"
  "$jq_bin" -e '.isIdle == false' "$(gq screensaver-held.json)" > /dev/null \
    || fail "game-quiet: the session went idle under the activity hold"
  "$jq_bin" -e '.isIdle == true' "$(gq screensaver-idle.json)" > /dev/null \
    || fail "game-quiet: the session never went idle 25s after the activity hold ended"
  local called released idle
  read -r called released idle < "$(gq times.txt)"
  echo "SMOKE_GAME_QUIET_ACTIVITY held $(awk -v a="$called" -v b="$released" 'BEGIN { printf "%.1f", b - a }')s after the call;" \
    "idle $(awk -v a="$released" -v b="$idle" 'BEGIN { printf "%.1f", b - a }')s after the release, against a 10s timeout"
}
