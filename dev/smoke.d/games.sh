# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --games: the launcher's games provider (fs-menu's `providers/games.rs`)
# over a Steam root and a Heroic config staged in the isolated HOME. Steam
# lists a second library in `libraryfolders.vdf`; between them they hold
# Smoke Quest (its picture the client's hashed jpg in `librarycache/<id>/`),
# Second Library Game (an older client's flat `<id>_header.jpg`), Portal
# Smoke (which a desktop entry running `steam steam://rungameid/620`
# already lists), a game still downloading (StateFlags 1026) and Proton
# Experimental. Heroic holds one Epic game with an icon and one GOG game
# titled off `store_cache/gog_library.json`.
#
# The Games mode lists exactly the four games, Proton, the partial
# install and the deduped Portal Smoke left out, every one but GOG's (which
# has no picture) drawn with its picture; a root search for "portal" lists
# the desktop entry and no game row. Smoke Quest typed for and run by a
# real Enter reaches the PATH-shimmed `steam` as exactly
# `steam://rungameid/1091500`, is a running `launch:steam_app_1091500` item
# until the shim's foot window of that app id maps, and gone after; the
# Epic game run reaches the `xdg-open` shim as its heroic:// URL.
leg_games_flag="--games"
leg_games_order=264
leg_games_compositors="hyprland shoji"
leg_games_claims="launcher=shared"
leg_games_needs="jq wtype convert foot"

games_shim_dir="$shot_dir/games-shim"
games_steam_calls="$shot_dir/games-steam-calls.txt"
games_open_calls="$shot_dir/games-xdg-open-calls.txt"
games_steam="$iso_home/.local/share/Steam"
games_lib2="$iso_home/SteamLibrary"
games_heroic="$iso_home/.config/heroic"

games_acf() {
  # appid, name, StateFlags, LastPlayed, library
  mkdir -p "$5/steamapps"
  printf '"AppState"\n{\n\t"appid"\t\t"%s"\n\t"name"\t\t"%s"\n\t"StateFlags"\t\t"%s"\n\t"LastPlayed"\t\t"%s"\n}\n' \
    "$1" "$2" "$3" "$4" > "$5/steamapps/appmanifest_$1.acf"
}

leg_games_fixture() {
  mkdir -p "$games_steam/steamapps" "$games_steam/appcache/librarycache/1091500" "$games_lib2/steamapps"
  cat > "$games_steam/steamapps/libraryfolders.vdf" <<EOF
"libraryfolders"
{
	"0"
	{
		"path"		"$games_steam"
	}
	"1"
	{
		"path"		"$games_lib2"
	}
}
EOF
  games_acf 1091500 "Smoke Quest" 4 300 "$games_steam"
  games_acf 1493710 "Proton Experimental" 4 0 "$games_steam"
  games_acf 440 "Second Library Game" 4 200 "$games_lib2"
  games_acf 620 "Portal Smoke" 4 100 "$games_lib2"
  games_acf 570 "Partial Game" 1026 0 "$games_lib2"
  "$convert_bin" -size 64x64 xc:'#d04020' "$games_steam/appcache/librarycache/1091500/0123456789abcdef0123456789abcdef01234567.jpg"
  "$convert_bin" -size 92x43 xc:'#2060d0' "$games_steam/appcache/librarycache/440_header.jpg"

  mkdir -p "$games_heroic/legendaryConfig/legendary" "$games_heroic/gog_store" "$games_heroic/store_cache" "$games_heroic/icons"
  printf '{"Fennec": {"app_name": "Fennec", "title": "Epic Smoke", "is_dlc": false}}\n' \
    > "$games_heroic/legendaryConfig/legendary/installed.json"
  printf '{"installed": [{"appName": "1207658924", "is_dlc": false, "platform": "linux"}]}\n' \
    > "$games_heroic/gog_store/installed.json"
  printf '{"games": [{"app_name": "1207658924", "title": "GOG Smoke"}], "__timestamp": {}}\n' \
    > "$games_heroic/store_cache/gog_library.json"
  "$convert_bin" -size 64x64 xc:'#30a050' "$games_heroic/icons/Fennec.png"

  mkdir -p "$iso_home/.local/share/applications"
  printf '[Desktop Entry]\nType=Application\nName=Portal Smoke\nExec=steam steam://rungameid/620\nIcon=steam_icon_620\n' \
    > "$iso_home/.local/share/applications/formalshell-games-620.desktop"

  # Steam's own launch hands the game to a running client; the shim maps a
  # window of the game's class two seconds on instead, so launch feedback
  # has a window to wait for.
  mkdir -p "$games_shim_dir"
  cat > "$games_shim_dir/steam" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "$games_steam_calls"
id=\${1##*/}
sleep 2
exec $foot_bin --app-id=steam_app_\$id sh -c 'sleep 300'
EOF
  cat > "$games_shim_dir/xdg-open" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "$games_open_calls"
EOF
  chmod +x "$games_shim_dir/steam" "$games_shim_dir/xdg-open"
  export PATH="$games_shim_dir:$PATH"
}

leg_games_timing() {
  leg_timing 60
}

leg_games_drive() {
  local script="$shot_dir/games-drive.sh"
  write_script "$script" <<EOF
#!/usr/bin/env bash
summoned() { call menu summon games > /dev/null 2>&1; call menu status; }
# The library is read off the UI thread on the launcher's first open.
call menu toggle > /dev/null 2>&1
sleep 1
until_jq 15 "$shot_dir/games-mode.json" 'any(.drawn[]; .id == "games.steam_app_1091500" and .picture)' summoned
until_settled
shoot "$shot_dir/games-mode.png"
call menu status > "$shot_dir/games-mode.json" 2>&1
call menu close > /dev/null 2>&1
sleep 0.5
call menu summon "" > /dev/null 2>&1
until_settled
call menu filter portal > /dev/null 2>&1
sleep 0.6
call menu status > "$shot_dir/games-portal.json" 2>&1
call menu filter "Smoke Quest" > /dev/null 2>&1
sleep 0.6
call menu status > "$shot_dir/games-search.json" 2>&1
shoot "$shot_dir/games-search.png"
"$wtype_bin" -k Return
sleep 0.5
status activity "$shot_dir/games-launch-running.json"
until_window steam_app_1091500 10
sleep 1
status activity "$shot_dir/games-launch-mapped.json"
"$wmctl_bin" -j clients > "$shot_dir/games-clients.json" 2>&1
pkill -f -- "--app-id=steam_app_1091500"
sleep 0.5
call menu summon "" > /dev/null 2>&1
until_settled
call menu filter "Epic Smoke" > /dev/null 2>&1
sleep 0.6
call menu status > "$shot_dir/games-epic.json" 2>&1
call menu activate 0 > /dev/null 2>&1
sleep 1
EOF
  add_cleanup "pkill -f -- '--app-id=steam_app_' || true"
  wm_exec_once "bash $script"
}

leg_games_assert() {
  local mode="$shot_dir/games-mode.json" f
  for f in games-mode games-search; do
    [ -s "$shot_dir/$f.png" ] || fail "games: no screenshot at $shot_dir/$f.png"
    f=${f//-/_}
    echo "SMOKE_${f^^}_SHOT $shot_dir/${f//_/-}.png"
  done
  [ -s "$mode" ] || fail "games: no menu status in the Games mode"
  echo "games: mode rows $("$jq_bin" -c '[.drawn[] | [.id, .picture]]' "$mode")"
  "$jq_bin" -e '[.drawn[].id | select(startswith("games."))] | sort
      == ["games.heroic_gog_1207658924", "games.heroic_legendary_Fennec", "games.steam_app_1091500", "games.steam_app_440"]' "$mode" > /dev/null \
    || fail "games: the Games mode does not list exactly the four games (no Proton, no partial install, Portal listed once as its entry)"
  "$jq_bin" -e '[.drawn[] | select(.id == "games.steam_app_1091500" or .id == "games.steam_app_440" or .id == "games.heroic_legendary_Fennec") | .picture] == [true, true, true]' "$mode" > /dev/null \
    || fail "games: a game with a picture on disk drew none"
  "$jq_bin" -e '[.drawn[].id] | index("games.steam_app_1091500") < index("games.steam_app_440")' "$mode" > /dev/null \
    || fail "games: the most recently played game does not lead"
  echo "SMOKE_GAMES_MODE four games, tools, partial installs and deduped ones left out"

  "$jq_bin" -e '[.drawn[].id] | index("apps.formalshell-games-620") != null and index("games.steam_app_620") == null' "$shot_dir/games-portal.json" > /dev/null \
    || fail "games: 'portal' does not list the desktop entry alone: $("$jq_bin" -c '[.drawn[].id]' "$shot_dir/games-portal.json")"
  "$jq_bin" -e '.cursorId == "games.steam_app_1091500"' "$shot_dir/games-search.json" > /dev/null \
    || fail "games: 'Smoke Quest' does not lead the root search: $("$jq_bin" -c '[.cursorId, [.drawn[].id]]' "$shot_dir/games-search.json")"
  [ "$(cat "$games_steam_calls" 2>/dev/null)" = "steam://rungameid/1091500" ] \
    || fail "games: steam was run with '$(cat "$games_steam_calls" 2>/dev/null)', not exactly steam://rungameid/1091500"
  "$jq_bin" -e '[.groups[] | select(.source == "launch:steam_app_1091500" and .state == "running")] | length == 1' "$shot_dir/games-launch-running.json" > /dev/null \
    || fail "games: the launch is not a running launch item: $(cat "$shot_dir/games-launch-running.json")"
  "$jq_bin" -e '[.groups[] | select(.source == "launch:steam_app_1091500")] | length == 0' "$shot_dir/games-launch-mapped.json" > /dev/null \
    || fail "games: the launch item outlived the game's window"
  echo "SMOKE_GAMES_LAUNCH steam got steam://rungameid/1091500 and the launch ended on its window"
  [ "$(cat "$games_open_calls" 2>/dev/null)" = "heroic://launch?appName=Fennec&runner=legendary" ] \
    || fail "games: xdg-open was run with '$(cat "$games_open_calls" 2>/dev/null)'"
  echo "SMOKE_GAMES_HEROIC xdg-open got heroic://launch?appName=Fennec&runner=legendary"
}
