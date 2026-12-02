# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --games: the launcher's games provider (fs-menu's `providers/games.rs`)
# over a Steam root and a Heroic config staged in the isolated HOME. Steam
# lists a second library in `libraryfolders.vdf`; between them they hold
# Smoke Quest (its picture the client's hashed jpg in `librarycache/<id>/`),
# Second Library Game (an older client's flat `<id>_header.jpg`), Portal
# Smoke (which a desktop entry running `steam steam://rungameid/620`
# already lists), a game still downloading (StateFlags 1026) and Proton
# Experimental. The Epic Games Launcher's `installations.jsonl` holds Fortnite
# Smoke (an incomplete record its complete one supersedes), Rocket Smoke, a
# DLC and a deleted game, titled off its catalog cache. Heroic holds Rocket
# Smoke too, one Epic game with an icon and one GOG game titled off
# `store_cache/gog_library.json`.
#
# The Games mode lists exactly the six games, Proton, the partial install,
# the deduped Portal Smoke, the DLC, the deleted game and Heroic's Rocket
# Smoke left out, the Steam and Heroic games with a picture on disk drawn
# with it; a root search for "portal" lists
# the desktop entry and no game row. Smoke Quest typed for and run by a
# real Enter reaches the PATH-shimmed `steam` as exactly
# `steam://rungameid/1091500`, is a running `launch:steam_app_1091500` item
# until the shim's foot window of that app id maps, and gone after; the
# Epic game run reaches the `xdg-open` shim as its heroic:// URL, and Fortnite
# Smoke as the launcher's `com.epicgames.launcher://apps/` link.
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
games_egl="$iso_home/.local/share/com.epicgames.eglv2"
games_fortnite_url="com.epicgames.launcher://apps/fn%3A4fe75bbc5a674f4f9b356b5c90567da5%3AFortnite?action=launch&silent=true"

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
  printf '{"Fennec": {"app_name": "Fennec", "title": "Epic Smoke", "is_dlc": false}, "Sugar": {"app_name": "Sugar", "title": "Rocket Smoke", "is_dlc": false}}\n' \
    > "$games_heroic/legendaryConfig/legendary/installed.json"
  printf '{"installed": [{"appName": "1207658924", "is_dlc": false, "platform": "linux"}]}\n' \
    > "$games_heroic/gog_store/installed.json"
  printf '{"games": [{"app_name": "1207658924", "title": "GOG Smoke"}], "__timestamp": {}}\n' \
    > "$games_heroic/store_cache/gog_library.json"
  "$convert_bin" -size 64x64 xc:'#30a050' "$games_heroic/icons/Fennec.png"

  mkdir -p "$games_egl/cache/prod"
  cat > "$games_egl/installations.jsonl" <<'EOF'
{"version":1,"writtenAt":"2026-12-02T17:33:50Z","entries":5}
{"installationId":"2210A7EAC9C193153BAA73C5715D1F0C","complete":false,"dir":"/g/Fortnite","platform":"Windows","namespace":"fn","itemId":"4fe75bbc5a674f4f9b356b5c90567da5","artifactId":"Fortnite","version":"1","tags":["DefaultGameplayChunk"]}
{"installationId":"8C1E0AA5B2D44A0F9C3E7D6B5A4F3E21","complete":true,"dir":"/g/Sugar","platform":"Windows","namespace":"9773aa1aa54f4f7b80e44bef04986cea","itemId":"530145df28a24424923f5828cc9031a1","artifactId":"Sugar","version":"1","tags":[]}
{"installationId":"0D1C2B3A495867768594A3B2C1D0E0F1","complete":true,"dir":"/g/Fortnite/DLC","platform":"Windows","namespace":"fn","itemId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","artifactId":"FortniteDLC","parentInstallationId":"2210A7EAC9C193153BAA73C5715D1F0C","version":"1","tags":[]}
{"installationId":"FFEEDDCCBBAA99887766554433221100","complete":true,"dir":"/g/Gone","platform":"Windows","namespace":"gone","itemId":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","artifactId":"Gone","deleted":true,"version":"1","tags":[]}
{"installationId":"2210A7EAC9C193153BAA73C5715D1F0C","complete":true,"dir":"/g/Fortnite","platform":"Windows","namespace":"fn","itemId":"4fe75bbc5a674f4f9b356b5c90567da5","artifactId":"Fortnite","version":"2","tags":["DefaultGameplayChunk"]}
EOF
  printf '{"items": {"4fe75bbc5a674f4f9b356b5c90567da5": {"item": {"title": "Fortnite Smoke", "keyImages": [{"type": "DieselGameBoxTall", "url": "https://cdn1.epicgames.com/x"}]}}, "530145df28a24424923f5828cc9031a1": {"item": {"title": "Rocket Smoke"}}}}\n' \
    > "$games_egl/cache/prod/catalog-cache.json"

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
call menu summon "" > /dev/null 2>&1
until_settled
call menu filter "Fortnite Smoke" > /dev/null 2>&1
sleep 0.6
call menu status > "$shot_dir/games-fortnite.json" 2>&1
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
      == ["games.epic_Fortnite", "games.epic_Sugar", "games.heroic_gog_1207658924", "games.heroic_legendary_Fennec", "games.steam_app_1091500", "games.steam_app_440"]' "$mode" > /dev/null \
    || fail "games: the Games mode does not list exactly the six games (no Proton, partial install, DLC or deleted game, Portal as its entry, Rocket Smoke as Epic's)"
  "$jq_bin" -e '[.drawn[] | select(.id == "games.steam_app_1091500" or .id == "games.steam_app_440" or .id == "games.heroic_legendary_Fennec") | .picture] == [true, true, true]' "$mode" > /dev/null \
    || fail "games: a game with a picture on disk drew none"
  "$jq_bin" -e '[.drawn[].id] | index("games.steam_app_1091500") < index("games.steam_app_440")' "$mode" > /dev/null \
    || fail "games: the most recently played game does not lead"
  echo "SMOKE_GAMES_MODE six games, tools, partial installs, DLC, deleted and deduped ones left out"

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
  [ "$(sed -n 1p "$games_open_calls" 2>/dev/null)" = "heroic://launch?appName=Fennec&runner=legendary" ] \
    || fail "games: xdg-open was first run with '$(cat "$games_open_calls" 2>/dev/null)'"
  echo "SMOKE_GAMES_HEROIC xdg-open got heroic://launch?appName=Fennec&runner=legendary"
  "$jq_bin" -e '.cursorId == "games.epic_Fortnite"' "$shot_dir/games-fortnite.json" > /dev/null \
    || fail "games: 'Fortnite Smoke' does not lead the root search: $("$jq_bin" -c '[.cursorId, [.drawn[].id]]' "$shot_dir/games-fortnite.json")"
  [ "$(sed -n 2p "$games_open_calls" 2>/dev/null)" = "$games_fortnite_url" ] \
    || fail "games: xdg-open was then run with '$(sed -n 2p "$games_open_calls" 2>/dev/null)', not $games_fortnite_url"
  echo "SMOKE_GAMES_EPIC xdg-open got $games_fortnite_url"
}
