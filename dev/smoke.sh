#!/usr/bin/env bash
# Hyprland smoke rig: the shell's runtime verification loop on the
# backend the redesign ships. Builds the shell, brings up an isolated
# Hyprland session, drives the legs a run asked for inside it, screenshots
# with grim, tears the session down, then asserts each leg's own evidence.
#
# One file per leg under dev/smoke.d/, sourced from here, each owning its
# flag, fixture, drive script and assertions. What a leg proves is in its
# own header; dev/smoke.d/README.md is the file contract.
#
# Two ways the session comes up, decided by what the machine can actually
# do (render_node_present and vkms_card_device below), never by a flag:
#   nested  the ordinary case and the only one a real host takes: Hyprland
#           is a Wayland client of the running session. aquamarine's wayland
#           backend needs the parent to advertise zwp_linux_dmabuf_v1, and
#           it allocates from the DRM render node that feedback names.
#   vkms    the VM rig and the mac rig, which load vkms, and take this
#           branch first: their parent, where there is one, is a pixman
#           wlroots session, so nesting dies
#           at CBackend::create() ("Missing protocols", then "no allocator
#           available"). Hyprland instead takes the software KMS card the
#           kernel's vkms module draws, pinned by AQ_DRM_DEVICES. The branch
#           is gated on that card's sysfs device really being vkms, so it
#           can never take a real GPU out from under a real session, and
#           opening it unprivileged needs seatd.
#
# D-Bus isolation: the whole
# Hyprland invocation runs under `dbus-run-session --`, giving the shell's
# NotificationServer a private session bus instead of the host's. The host's
# is owned by DMS, and acquiring org.freedesktop.Notifications on it would
# steal that name out from under the real desktop. Verified every run: the
# host's `busctl --user status org.freedesktop.Notifications` owner PID must
# be identical before and after.
#
# Host-session safety: the Hyprland invocation and everything it spawns runs
# under an isolated HOME/XDG_*_HOME, never this user's own. Without it the
# ThemeEngine re-executes the owner's real matugen post_hooks against the
# live desktop (observed 2026-07-27). XDG_RUNTIME_DIR stays the host's,
# since the session has to publish its sockets somewhere the drive scripts
# can reach; the shell's single-instance lock keys its socket on
# WAYLAND_DISPLAY for exactly that reason.
set -Eeuo pipefail
# errexit ends the run without a word, in this file and in every leg it
# sources, so name the command that ended it.
# 141 is a reader closing a pipe early (head), which ends nothing.
trap 'rc=$?; [ "$rc" = 141 ] || echo "SMOKE_FAIL: ${BASH_SOURCE[0]}:$LINENO: $BASH_COMMAND exited $rc" >&2' ERR
script_dir="$(cd "$(dirname "$0")" && pwd)"
cd "$script_dir/.."

# Both temp dirs exist before the leg files are sourced: a leg names its own
# artifacts off them at source time, so a leg that is off this run still has
# readable paths for the leg that coordinates with it.
shot_dir=$(mktemp -d)
iso_home=$(mktemp -d)
# The settings file the shell reads. rig.sh holds rig_password.
settings_path="$iso_home/.config/formalshell/settings.json"
. "$script_dir/rig.sh"
# The compositor the session runs, behind dev/compositor/<name>.sh: its
# launch, its config and $wmctl_bin, the hyprctl-shaped reads and dispatches
# every leg goes through.
FS_COMPOSITOR=${FS_COMPOSITOR:-hyprland}
case $FS_COMPOSITOR in
  hyprland | shoji) ;;
  *) echo "SMOKE_FAIL: FS_COMPOSITOR=$FS_COMPOSITOR is neither hyprland nor shoji" >&2; exit 1 ;;
esac
# shellcheck source=/dev/null
. "$script_dir/compositor/$FS_COMPOSITOR.sh"
# Every drive sources this (wm_exec_once), written once the binaries are
# resolved. pw_load_module lists the PipeWire modules a run loaded here.
drive_lib="$shot_dir/drive-lib.sh"
pw_modules_path="$shot_dir/pw-modules.txt"

# The rig runs eight slot users side by side on one host, and a leg that
# counts or kills processes by name would see every other slot's shell, cava
# and slurp. Here pgrep and pkill see this user's own, unless a leg names a
# user itself (--installed's podman uid).
proc_shim_dir="$shot_dir/proc-shim"
mkdir -p "$proc_shim_dir"
for tool in pgrep pkill; do
  real=$(command -v "$tool") || continue
  printf '#!/bin/sh\ncase " $* " in *" -u "*|*" -U "*|*" --euid "*|*" --uid "*) exec %s "$@" ;; esac\nexec %s -u "$(id -u)" "$@"\n' "$real" "$real" > "$proc_shim_dir/$tool"
  chmod 755 "$proc_shim_dir/$tool"
done
# A slot user is in the video group, which may write the host's own
# backlight: --overnight dimmed the g815's panel to 1% every run. A leg that
# wants brightnessctl puts its own shim ahead of this one (--brightness).
printf '#!/bin/sh\necho "Failed to read any devices of class '"'"'backlight'"'"'." >&2\nexit 1\n' > "$proc_shim_dir/brightnessctl"
chmod 755 "$proc_shim_dir/brightnessctl"
export PATH="$proc_shim_dir:$PATH"

legs=()
active_legs=()
fixture_cleanup=""
shell_env=""

leg_on() {
  local v="leg_${1}_on"
  [ "${!v:-false}" = true ]
}

leg_arg() {
  local v="leg_${1}_arg"
  printf '%s' "${!v:-}"
}

# leg_timing <seconds>: how long a leg's turn may take, from its drive's
# start to its end. The drives run one after another, so the session's
# timeout is the sum over the legs that drive, each at least
# leg_default_seconds, past the session's own start.
leg_timing() {
  leg_seconds=$1
}

# Every settings fixture is a jq assignment over the base file, applied in
# leg order (`.bar.layout.right = [...]`, `del(.location)`), so two legs
# writing keys of one object both land; two writing the same key are a
# claim conflict.
settings_pins=()
settings_pin() {
  settings_pins+=("$1")
}

# A line for the teardown script, run after the run's own frame and before
# the compositor exits.
add_cleanup() {
  if [ -n "$fixture_cleanup" ]; then
    fixture_cleanup="$fixture_cleanup
$1"
  else
    fixture_cleanup="$1"
  fi
}

# Every leg is a standalone script rather than an inline autostart string:
# `menu select`'s JSON array argument would otherwise have to survive both
# this generator and Hyprland's own config parsing.
write_script() {
  local path="$1"
  cat > "$path"
  chmod +x "$path"
}

# A loopback port of this run's own past `base`: the slot users share one
# host's loopback, so a leg's listener sits at base plus the slot's digit
# (fstest0 to fstest7), or past base+100 off the uid for any other user.
slot_port() {
  case "${USER:-}" in
    fstest[0-9]) echo $(($1 + ${USER#fstest})) ;;
    *) echo $(($1 + 100 + $(id -u) % 9000)) ;;
  esac
}

# flat_wallpaper <path> <colour>: a wallpaper of one colour at the
# output's size, from a fixture or a drive.
flat_wallpaper() {
  "$convert_bin" -size "${out_w}x${out_h}" "xc:$2" "$1"
}

# radio_station <port> <track.mp3>: a station on loopback, from a leg's
# fixture. Writes a minute of 440 Hz to <track> and `<track>-server.sh`
# beside it, which a drive starts in the background: ffmpeg's listener
# serves one client and exits, so it loops to let the station be tuned
# again. It closes every inherited fd above stderr first (the caller's
# flock fd among them).
radio_station() {
  local port="$1" track="$2" server="${2%.mp3}-server.sh"
  "$ffmpeg_bin" -nostdin -loglevel error -f lavfi -i "sine=frequency=440:sample_rate=44100" -t 60 \
    -c:a libmp3lame -b:a 128k -y "$track"
  write_script "$server" <<EOF
#!/usr/bin/env bash
for fd in /proc/\$\$/fd/*; do n=\${fd##*/}; [ "\$n" -gt 2 ] && eval "exec \$n>&-"; done 2>/dev/null
while true; do
  "$ffmpeg_bin" -nostdin -loglevel error -re -i "$track" -c copy -f mp3 \
    -listen 1 "http://127.0.0.1:$port/station.mp3"
  sleep 0.5
done
EOF
  add_cleanup "pkill -f '$server' 2>/dev/null || true"
  add_cleanup "pkill -f 'listen 1 http://127.0.0.1:$port' 2>/dev/null || true"
}

# radio_favourite <id> <name> <port>: Radio Atlas's saved state holding one
# favourite, the radio_station on <port>.
radio_favourite() {
  local state_dir="$iso_home/.local/state/formalshell"
  mkdir -p "$state_dir"
  cat > "$state_dir/radio-atlas.json" <<EOF
{"favorites":[{"uuid":"$1","name":"$2","url":"http://127.0.0.1:$3/station.mp3","homepage":"","favicon":"","country":"","countryCode":"","state":"","language":"","tags":"","codec":"MP3","bitrate":128,"votes":0,"clicks":0,"latitude":null,"longitude":null}],"recent":[],"volume":40,"output":""}
EOF
}

# The session's output scale: the g815 panel's 1.25 unless the run asks
# for one (FS_SMOKE_SCALE) or carries a leg declaring leg_<n>_scale1, one
# whose probes still read fixed pixels. Set before the legs are sourced,
# since a leg may read it there; dev/remote.sh's lists run every line at
# 1.25 and again at 1.
smoke_scale_asked=${FS_SMOKE_SCALE:-}
export FS_SMOKE_SCALE=${FS_SMOKE_SCALE:-1.25}

# The manifest every other tool reads (dev/remote.sh, dev/vm.sh,
# dev/smoke-affected.py): each leg's flag and what it declares, in order. A
# leg's helpers are the dev/*.py scripts its code (comments aside) names.
# Each leg is read in a subshell of its own: one that does not source is
# listed with its flag (read off the file) and an `error`, and costs only
# its own runs.
if [ "${1:-}" = --manifest ]; then
  sep=$'\037'
  manifest_record() {
    local leg_file=$1 leg_name=$2 field
    # shellcheck source=/dev/null
    . "$leg_file" || return 1
    for field in flag order needs env commits vm_only budget scale1; do
      eval "m_$field=\${leg_${leg_name}_$field:-}"
    done
    m_claims=""
    if declare -F "leg_${leg_name}_drive" >/dev/null && ! grep -q "^[[:space:]]*leg_${leg_name}_claims=" "$leg_file"; then
      m_claims="drives and declares no leg_${leg_name}_claims"
    fi
    printf '%s\n' "$leg_name$sep$m_flag$sep${m_order:-500}$sep$m_needs$sep$m_env$sep$(manifest_helpers "$leg_file")$sep$m_commits$sep$m_vm_only$sep$m_budget$sep$m_scale1$sep$m_claims"
  }
  manifest_helpers() {
    grep -v '^[[:space:]]*#' "$1" | grep -oE 'dev/[A-Za-z0-9_-]+\.py' | sort -u | paste -sd ' ' - || true
  }
  for leg_file in "$script_dir"/smoke.d/*.sh; do
    leg_name=$(basename "$leg_file" .sh)
    if ! record=$( (manifest_record "$leg_file" "$leg_name") 2>/dev/null ); then
      flag=$(sed -n "s/^leg_${leg_name}_flag=[\"']\(.*\)[\"']\$/\1/p" "$leg_file" | head -1 || true)
      err=$(bash -n "$leg_file" 2>&1 | head -1 || true)
      record="$leg_name$sep$flag${sep}500$sep$sep$sep$(manifest_helpers "$leg_file")$sep$sep$sep$sep${sep}${err:-does not source}"
    fi
    printf '%s\n' "$record"
  done | jq -R '
    split("\u001f") as $f
    | ($f[3] | split(" ") | map(select(. != ""))) as $needs
    | ($f[6] | split(" ") | map(select(. != ""))) as $c
    | {leg: $f[0], flag: $f[1], order: ($f[2] | tonumber), vm_only: ($f[7] != ""), budget: ($f[8] != ""),
       scale1: ($f[9] != ""), needs: $needs,
       env: ($f[4] | split(" ") | map(select(. != ""))),
       helpers: ($f[5] | split(" ") | map(select(. != ""))),
       commits: (if ($c | length) == 2 then [{dir: $c[0], glob: $c[1]}] else [] end),
       error: $f[10]}' | jq -s '{legs: (sort_by([.order, .leg]) | map(if .error == "" then del(.error) else . end))}'
  rm -rf "$shot_dir" "$iso_home"
  exit 0
fi

# A leg that does not parse is left unsourced, so it fails only a run that
# asks for its flag (read off the file), never a run of the other legs.
broken_flags=()
broken_errors=()
for leg_file in "$script_dir"/smoke.d/*.sh; do
  leg_name=$(basename "$leg_file" .sh)
  if ! err=$(bash -n "$leg_file" 2>&1); then
    flag=$(sed -n "s/^leg_${leg_name}_flag=[\"']\(.*\)[\"']\$/\1/p" "$leg_file" | head -1 || true)
    broken_flags+=("${flag%% *}")
    broken_errors+=("$leg_name ($leg_file): $(printf '%s' "$err" | head -1)")
    continue
  fi
  # shellcheck source=/dev/null
  . "$leg_file"
  legs+=("$leg_name")
done

# Sourcing is alphabetical; the flag list, the settings fragments, the
# autostart lines and the results all follow leg_<name>_order instead.
leg_order_list() {
  local n v
  for n in "${legs[@]}"; do
    v="leg_${n}_order"
    printf '%s %s\n' "${!v:-500}" "$n"
  done | sort -k1,1n -k2,2
}
ordered=()
while read -r _ leg_name; do
  ordered+=("$leg_name")
done < <(leg_order_list)
legs=("${ordered[@]}")


usage() {
  local n v line=""
  for n in "${legs[@]}"; do
    v="leg_${n}_flag"
    line="$line [${!v}]"
  done
  echo "usage: $0$line" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  matched=false
  for leg_name in "${legs[@]}"; do
    flag_var="leg_${leg_name}_flag"
    flag_decl="${!flag_var}"
    [ "$1" = "${flag_decl%% *}" ] || continue
    matched=true
    eval "leg_${leg_name}_on=true"
    if [ "$flag_decl" = "${flag_decl%% *}" ]; then
      shift
    else
      [ $# -ge 2 ] || usage
      eval "leg_${leg_name}_arg=\$2"
      shift 2
    fi
    break
  done
  if ! $matched; then
    for i in ${broken_flags[@]+"${!broken_flags[@]}"}; do
      if [ "$1" = "${broken_flags[$i]}" ]; then
        echo "SMOKE_FAIL: $1 is a leg that does not parse: ${broken_errors[$i]}" >&2
        exit 1
      fi
    done
    usage
  fi
done

for leg_name in "${legs[@]}"; do
  if leg_on "$leg_name"; then active_legs+=("$leg_name"); fi
done
# A bare run is the base leg.
if [ ${#active_legs[@]} -eq 0 ]; then
  leg_base_on=true
  active_legs=(base)
fi

# A leg runs under the compositors its leg_<n>_compositors names, Hyprland
# alone when it names none: its config lines and its $wmctl_bin calls are
# written for those. FS_SMOKE_ANY_COMPOSITOR=1 runs it anyway, to find out
# whether a leg holds under another one before it says so.
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  [ "${FS_SMOKE_ANY_COMPOSITOR:-}" = 1 ] && break
  compositors_var="leg_${leg_name}_compositors"
  case " ${!compositors_var:-hyprland} " in
    *" $FS_COMPOSITOR "*) ;;
    *)
      flag_var="leg_${leg_name}_flag"
      echo "SMOKE_FAIL: ${!flag_var%% *} runs under ${!compositors_var:-hyprland}, not FS_COMPOSITOR=$FS_COMPOSITOR" >&2
      exit 1 ;;
  esac
done

for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  scale1_var="leg_${leg_name}_scale1"
  [ -n "${!scale1_var:-}" ] || continue
  if [ -n "$smoke_scale_asked" ] && [ "$smoke_scale_asked" != 1 ]; then
    flag_var="leg_${leg_name}_flag"
    echo "usage: ${!flag_var%% *} runs at scale 1 (${!scale1_var}), not FS_SMOKE_SCALE=$smoke_scale_asked" >&2
    exit 1
  fi
  FS_SMOKE_SCALE=1
done
echo "output scale: $FS_SMOKE_SCALE"
# The output's size in logical pixels, the space the shell's rects and a
# virtual pointer's moves are in, for a drive placing something against an
# edge before any frame is read. out_w and out_h are the mode
# wm_base_config asks for, until the session reports the size it got.
out_w=1920
out_h=1080
logical_w=$(awk -v s="$FS_SMOKE_SCALE" -v w="$out_w" 'BEGIN { printf "%d", w / s + 0.5 }')
logical_h=$(awk -v s="$FS_SMOKE_SCALE" -v h="$out_h" 'BEGIN { printf "%d", h / s + 0.5 }')
# The scale a frame will be at, until the session reports the one it got.
out_scale=$FS_SMOKE_SCALE

# The session's own start (the shell up, the desktop arrived, the fixture
# window mapped) and its teardown, then each leg's turn (leg_timing).
session_timeout=30
leg_default_seconds=45

for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_validate" >/dev/null; then "leg_${leg_name}_validate"; fi
done

# What a leg owns in the session, declared as leg_<n>_claims by every leg
# that drives (`none` when it owns nothing; a validate may add to it):
# `name` alone owns it, `name=value` shares it with every claim
# of the same name and value. Names are dotted (a settings key, a surface:
# `launcher`, `screen`, `pointer`, `focus` for the window holding the
# keyboard), and a name covers every name under it,
# so `bar.layout=default` and `bar.layout.right` meet. A `session` claim
# owns the whole run, beside only a leg_<n>_rider that pins a setting and
# drives nothing. A leg_<n>_vm_only leg needs the real system bus.
leg_claims() {
  local v="leg_${1}_claims" vm="leg_${1}_vm_only"
  [ "${!v:-}" = none ] || printf '%s' "${!v:-}"
  [ -z "${!vm:-}" ] || printf ' bus.system=real'
}
claims_meet() {
  local a=$1 b=$2 an=${1%%=*} bn=${2%%=*}
  case "$an." in "$bn".*) ;; *) case "$bn." in "$an".*) ;; *) return 1 ;; esac ;; esac
  [ "$an" = "$bn" ] && [ "$a" != "$an" ] && [ "$a" = "$b" ] && return 1
  return 0
}
claims_refuse() {
  echo "usage: --${1//_/-} and --${2//_/-} both claim $3, run them separately" >&2
  exit 1
}
leg_has_claim() {
  case " $(leg_claims "$1") " in *" $2 "*) return 0 ;; esac
  return 1
}
leg_is_rider() {
  local v="leg_${1}_rider"
  [ -n "${!v:-}" ]
}
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  claims_var="leg_${leg_name}_claims"
  if declare -F "leg_${leg_name}_drive" >/dev/null && [ -z "${!claims_var:-}" ]; then
    echo "--${leg_name//_/-} drives and declares no leg_${leg_name}_claims" >&2
    exit 1
  fi
done
for ((i = 0; i < ${#active_legs[@]}; i++)); do
  a=${active_legs[i]}
  for ((j = i + 1; j < ${#active_legs[@]}; j++)); do
    b=${active_legs[j]}
    if { leg_has_claim "$a" session && ! leg_is_rider "$b"; } || { leg_has_claim "$b" session && ! leg_is_rider "$a"; }; then
      claims_refuse "$a" "$b" session
    fi
    for x in $(leg_claims "$a"); do
      for y in $(leg_claims "$b"); do
        if claims_meet "$x" "$y"; then claims_refuse "$a" "$b" "$x and $y"; fi
      done
    done
  done
done

# Only the base run gets the focused fixture window: every other leg's own
# screenshot exists to show a summoned surface instead. A leg that
# photographs the ordinary desktop
# anyway declares leg_<name>_fixture_window=keep.
fixture_window_mode=true
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  keep_var="leg_${leg_name}_fixture_window"
  if [ "${!keep_var:-}" != "keep" ]; then fixture_window_mode=false; fi
done

# FS_RESULT names a result built elsewhere and copied in (an unpacked
# release tarball has the same layout), for a host that must not build
# (e1504g): the result link points at it and nothing is compiled here.
# dev/build.sh leaves result a directory, which `ln -sfn` would link into.
if [ -n "${FS_RESULT:-}" ]; then
  rm -rf result
  ln -s "$FS_RESULT" result
else
  dev/build.sh || { echo "SMOKE_FAIL: dev/build.sh failed" >&2; exit 1; }
fi

# The tools a leg names in leg_<name>_needs, resolved once, on demand, into
# <name>_bin (dashes as underscores): <name> <command> <openSUSE package>. A
# need with more to it than a path is a need_<name> function below.
tool_table="
grim grim grim
foot foot foot
notify_send notify-send libnotify-tools
wlrctl wlrctl wlrctl
wpctl wpctl wireplumber
jq jq jq
tesseract tesseract tesseract-ocr
wl_copy wl-copy wl-clipboard
wl_paste wl-paste wl-clipboard
pactl pactl pulseaudio-utils
ffmpeg ffmpeg ffmpeg
ffprobe ffprobe ffmpeg
pw_cat pw-cat pipewire-tools
pw_record pw-record pipewire-tools
pw_loopback pw-loopback pipewire-tools
strace strace strace
taskset taskset util-linux
file file file
git git git-core
gnome_keyring_daemon gnome-keyring-daemon gnome-keyring
"

need_bin() {
  local name row cmd pkg
  for name in "$@"; do
    [ -n "$name" ] || continue
    name=${name//-/_}
    if declare -F "need_$name" > /dev/null; then
      "need_$name"
      continue
    fi
    row=$(awk -v n="$name" '$1 == n' <<< "$tool_table")
    [ -n "$row" ] || { echo "SMOKE_FAIL: no tool $name in dev/smoke.sh's tool table" >&2; exit 1; }
    read -r _ cmd pkg <<< "$row"
    need_tool "${name}_bin" "$cmd" "$pkg"
  done
}

# need_tool <var> <command> <openSUSE package>: the command's path into var,
# or the run fails naming the package that carries it.
need_tool() {
  local path
  [ -z "${!1:-}" ] || return 0
  path=$(command -v "$2" 2>/dev/null) \
    || { echo "SMOKE_FAIL: $2 is not on PATH; install the openSUSE package $3" >&2; exit 1; }
  printf -v "$1" '%s' "$path"
}

# openSUSE's ImageMagick policy refuses the TXT coder the legs read pixels
# through, so `txt:-` goes to dev/im-txt.py, which prints the same
# enumeration off the raw coders; every other call runs convert itself.
need_convert() {
  local real
  need_tool real convert ImageMagick
  convert_bin="$shot_dir/convert"
  printf '#!/bin/sh\nexec python3 %s %s "$@"\n' "$PWD/dev/im-txt.py" "$real" > "$convert_bin"
  chmod 755 "$convert_bin"
}
# Hyprland drops the first key a new virtual keyboard sends when it lands
# with the keymap upload, so `wtype ab` typed only b and a lone `wtype -k
# Escape` nothing. Every run sleeps first, giving the keymap a frame to land.
need_wtype() {
  local real
  need_tool real wtype wtype
  wtype_bin="$shot_dir/wtype"
  printf '#!/bin/sh\nexec %s -s 100 "$@"\n' "$real" > "$wtype_bin"
  chmod 755 "$wtype_bin"
}

# openSUSE's mpv-mpris installs the script where mpv never looks on its own;
# the run's mpv wrapper below passes it with --script=. Arch's installs it
# in /etc/mpv/scripts, which mpv loads itself, so it is not passed again.
need_mpv() {
  need_tool mpv_bin mpv mpv
  mpv_mpris=/usr/lib64/mpv/mpris.so
  [ -f "$mpv_mpris" ] && return
  mpv_mpris=
  [ -f /etc/mpv/scripts/mpris.so ] || { echo "SMOKE_FAIL: no MPRIS script for mpv at /usr/lib64/mpv/mpris.so or /etc/mpv/scripts/mpris.so; install the package mpv-mpris" >&2; exit 1; }
}

# python3 with PyGObject, which the D-Bus stubs (dev/sni-stub.py,
# dev/bluez-stub.py, ...) import.
need_python3() {
  need_tool python3_bin python3 python3
  "$python3_bin" -c 'import gi' >/dev/null 2>&1 \
    || { echo "SMOKE_FAIL: $python3_bin cannot import gi; install the openSUSE package python3-gobject" >&2; exit 1; }
}

# python3 with PIL, which the frame readers (dev/panel-language.py, ...)
# import.
need_pil() {
  need_tool python3_bin python3 python3
  "$python3_bin" -c 'import PIL' >/dev/null 2>&1 \
    || { echo "SMOKE_FAIL: $python3_bin cannot import PIL; install the openSUSE package python3-Pillow" >&2; exit 1; }
}

need_pipewire() {
  need_tool pw_dump_bin pw-dump pipewire-tools
  need_tool pw_cli_bin pw-cli pipewire-tools
  need_tool pw_loopback_bin pw-loopback pipewire-tools
}

# No fallback pkexec: one without the setuid bit cannot escalate at all, so
# this has to already be the wrapper-owned binary a real polkit host installs.
need_pkexec() {
  if [ -z "${pkexec_bin:-}" ]; then
    if command -v pkexec >/dev/null 2>&1; then
      pkexec_bin=$(command -v pkexec)
    else
      echo "SMOKE_FAIL: pkexec not found on PATH, this leg needs a real security.polkit.enablePkexecWrapper host (the setuid wrapper), not a nix fallback" >&2
      exit 1
    fi
    # pkexec resets PATH to its own compiled-in secure default before exec'ing
    # the target, so it gets an absolute path. `type -P`, not `command -v`: bash's own
    # builtin shadows the real binary and command -v returns the bare word.
    polkit_true_bin=$(type -P true)
  fi
}

# A second, independent localsend-cli standing in for a real second device:
# the one the result's helpers carry (dev/build.sh), the same build the
# shell sends with.
need_localsend_cli() {
  [ -z "${localsend_cli_bin:-}" ] || return 0
  localsend_cli_bin="$PWD/result/lib/formalshell/bin/localsend-cli"
  [ -x "$localsend_cli_bin" ] || { echo "SMOKE_FAIL: no localsend-cli in the result's helpers ($localsend_cli_bin)" >&2; exit 1; }
}

wm_need
need_bin grim jq
if $fixture_window_mode; then
  need_bin foot convert
fi
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  needs_var="leg_${leg_name}_needs"
  leg_needs=()
  read -r -a leg_needs <<< "${!needs_var:-}" || true
  need_bin ${leg_needs[@]+"${leg_needs[@]}"}
done

# The one way a leg reaches the shell: `$ipc call <target> <fn> [args...]`,
# shell-quoted so it pastes into a generated script as it stands: the
# package's own `formalshell-ipc`, the same command a user's binds run.
printf -v ipc '%q' "$PWD/result/bin/formalshell-ipc"

# A dead Wayland socket file outlives its compositor (nothing left to unlink
# it), so a value read back out of the systemd user environment has to be
# checked against a live listener rather than mere existence.
wayland_socket_live() {
  ss -xl 2>/dev/null | awk -v p="$1" '$1 == "u_str" && $2 == "LISTEN" && $5 == p { found=1 } END { exit !found }'
}

wayland_display="${WAYLAND_DISPLAY:-}"
if [ -z "$wayland_display" ]; then
  fallback=$(systemctl --user show-environment 2>/dev/null | sed -n 's/^WAYLAND_DISPLAY=//p')
  if [ -n "$fallback" ] && wayland_socket_live "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/$fallback"; then
    wayland_display="$fallback"
  fi
fi

# A nested Hyprland imports its own environment into the systemd user
# manager it shares with the host session (PATH, XDG_DATA_DIRS and the
# instance signature among them), and for the whole run anything that
# restarts formalshell.service lands the live shell on the nested display.
# HYPRLAND_NO_SD_VARS in session_env gates two of Hyprland's three call
# sites; 0.56's CExecutor runs `systemctl --user import-environment` on its
# start event with no such check (src/config/supplementary/executor/
# Executor.cpp). So the session's PATH starts with a systemctl that drops
# every environment write and runs the real one for anything else, logging
# what it dropped. Every name Hyprland imports is still put back as it was
# at exit, or unset if it was not there, as the backstop.
host_env_names="DISPLAY WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE XDG_CURRENT_DESKTOP QT_QPA_PLATFORMTHEME PATH XDG_DATA_DIRS"
# The user manager `systemctl --user` reaches: its own runtime dir and the
# moment it started, empty when none answers. The restore writes only to the
# manager the snapshot came from; on another (a run whose XDG_RUNTIME_DIR or
# bus changed, a restarted manager, none at the start) it would unset PATH
# and WAYLAND_DISPLAY in someone else's session.
host_manager_id() {
  local started runtime
  started=$(systemctl --user show --value -p UserspaceTimestampMonotonic 2>/dev/null) || return 0
  runtime=$(systemctl --user show-environment 2>/dev/null | sed -n 's/^XDG_RUNTIME_DIR=//p') || return 0
  [ -n "$started" ] && [ "$started" != 0 ] || return 0
  printf '%s started=%s\n' "$runtime" "$started"
}
host_manager_before=$(host_manager_id)
host_env_before=$(systemctl --user show-environment 2>/dev/null || true)
host_wayland_before=$(printf '%s\n' "$host_env_before" | sed -n 's/^WAYLAND_DISPLAY=//p')
host_env_mid_path="$shot_dir/host-env-mid.txt"
sd_shim_dir="$shot_dir/sd-shim"
sd_shim_log="$shot_dir/sd-shim.log"
mkdir -p "$sd_shim_dir"
write_script "$sd_shim_dir/systemctl" <<EOF
#!/usr/bin/env bash
for arg in "\$@"; do
  case "\$arg" in
    import-environment|set-environment|unset-environment)
      echo "dropped: systemctl \$*" >> "$sd_shim_log"
      exit 0 ;;
  esac
done
exec $(printf '%q' "$(command -v systemctl)") "\$@"
EOF
restore_host_env() {
  local name line now
  now=$(host_manager_id)
  if [ -z "$host_manager_before" ] || [ "$now" != "$host_manager_before" ]; then
    echo "smoke: host env not restored: the user manager reached now (${now:-none}) is not the one read at the start (${host_manager_before:-none})" >&2
    return 0
  fi
  for name in $host_env_names; do
    line=$(printf '%s\n' "$host_env_before" | grep -m1 "^$name=" || true)
    if [ -n "$line" ]; then
      systemctl --user set-environment "$line" 2>/dev/null || true
    else
      systemctl --user unset-environment "$name" 2>/dev/null || true
    fi
  done
}
# pw_load_module <module> [args...]: a PipeWire module loaded through pactl
# for the run, its id printed and listed. The slot's PipeWire outlives the
# session, so pw_unload_modules runs at the session's teardown (drives.sh) and
# again on exit, for a run that never reached it. Both reach a drive through
# the drive library.
pw_load_module() {
  local id
  id=$("${pactl_bin:-pactl}" load-module "$@") || return 1
  echo "$id" >> "$pw_modules_path"
  echo "$id"
}
pw_unload_modules() {
  local id
  [ -s "$pw_modules_path" ] || return 0
  while read -r id; do "${pactl_bin:-pactl}" unload-module "$id" 2>/dev/null || true; done < "$pw_modules_path"
  : > "$pw_modules_path"
}

system_bus_pid=""
quiet_sink_module=""
on_exit() {
  local leg
  restore_host_env
  for leg in ${active_legs[@]+"${active_legs[@]}"}; do
    if declare -F "leg_${leg}_cleanup" > /dev/null; then "leg_${leg}_cleanup" || true; fi
  done
  if [ -n "$system_bus_pid" ]; then kill "$system_bus_pid" 2>/dev/null || true; fi
  if [ -n "$quiet_sink_module" ]; then "$pactl_bin" unload-module "$quiet_sink_module" 2>/dev/null || true; fi
  pw_unload_modules
}
trap on_exit EXIT

# A nested run shares the host's PipeWire, so a leg's mpv would play its
# noise and tones out of the real speakers. Every leg's mpv goes to a null
# sink of the run's own instead, and the shell's cava reads that sink's
# monitor, since its default source would now hear nothing. The wrapper
# also loads the MPRIS script need_mpv found, and execs, so a leg's $! is
# still mpv's own pid.
if [ -n "${mpv_bin:-}" ]; then
  need_bin pactl
  quiet_sink="fs_smoke_$$"
  quiet_sink_module=$("$pactl_bin" load-module module-null-sink "sink_name=$quiet_sink" sink_properties=device.description=SmokeQuiet)
  write_script "$shot_dir/mpv" <<WRAP
#!/usr/bin/env bash
exec "$mpv_bin" ${mpv_mpris:+--script="$mpv_mpris"} --audio-device=pipewire/$quiet_sink "\$@"
WRAP
  mpv_bin="$shot_dir/mpv"
  shell_env="${shell_env:+$shell_env }FS_CAVA_SOURCE=$quiet_sink.monitor"
fi

# A render node is the cheap stand-in for "this machine can nest": both
# halves of aquamarine's wayland backend (the parent's dmabuf advertisement
# and the allocator opened from that feedback's main device) come from one,
# and no software path substitutes for it. A KMS-only card cannot allocate
# dumb buffers from a second, non-master process, which is exactly what a
# nested compositor is.
render_node_present() {
  for node in /dev/dri/renderD*; do
    [ -e "$node" ] && return 0
  done
  return 1
}

# The driver name is not readable off card*/device/driver (vkms sits on the
# faux bus, whose symlink says faux_driver), but the device path itself is
# /sys/devices/faux/vkms/..., which nothing else produces. A card has one DRM
# master, so the mac rig makes one per slot user through vkms's configfs,
# /sys/devices/faux/vkms-<user>, and a slot takes its own.
vkms_card_device() {
  local sysfs any=""
  for sysfs in /sys/class/drm/card[0-9]*; do
    [ -e "$sysfs/device" ] || continue
    case "$(readlink -f "$sysfs/device")" in
      */vkms-"$(id -un)") echo "/dev/dri/$(basename "$sysfs")"; return 0 ;;
      */vkms-*) ;;
      */vkms*) any=${any:-/dev/dri/$(basename "$sysfs")} ;;
    esac
  done
  [ -n "$any" ] && echo "$any"
}

# vkms first: a rig that loads it means it (the header has why).
session_mode=""
vkms_device=""
if vkms_device=$(vkms_card_device); then
  session_mode="vkms"
elif [ -n "$wayland_display" ] && render_node_present; then
  session_mode="nested"
else
  echo "SMOKE_FAIL: no way to bring up Hyprland here: no live parent session with a DRM render node to nest in, and no vkms card to render on" >&2
  exit 1
fi

# System bus isolation: dbus-run-session below only replaces the session
# bus. On a real host the system bus is the machine's own, so a nested
# shell's network panel reaches the real NetworkManager (a driven run took
# g815's Wi-Fi down, 2026-10-09), and BlueZ, UPower, logind and polkit the
# same way. A nested run gets a private system bus with nothing on it, so
# each of those services shows its unavailable state. Exported rather than
# put in session_env so a takeover leg's own sessions and every helper
# started from here inherit it too. sudo resets the environment, so a leg
# that needs root or a real system service declares leg_<n>_vm_only and is
# refused here. The VM rig keeps its system bus, which is the VM's own. The
# mac rig (dev/mac-vm.sh) renders on vkms like the VM rig but carries no
# real daemons, so it is isolated the same way; its spec writes
# /etc/formalshell-rig/kind. It also refuses leg_<n>_budget legs, whose
# numbers hold on g815 alone.
rig_kind=$(cat /etc/formalshell-rig/kind 2>/dev/null || true)
if [ "$session_mode" = "nested" ] || [ "$rig_kind" = mac ]; then
  for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
    vm_only_var="leg_${leg_name}_vm_only"
    budget_var="leg_${leg_name}_budget"
    flag_var="leg_${leg_name}_flag"
    flag_decl="${!flag_var}"
    if [ -n "${!vm_only_var:-}" ]; then
      if [ "$rig_kind" = mac ]; then
        echo "SMOKE_FAIL: ${flag_decl%% *} needs the VM rig, not the mac rig: ${!vm_only_var}" >&2
      else
        echo "SMOKE_FAIL: ${flag_decl%% *} needs the VM rig (dev/vm.sh smoke, which dev/remote.sh smoke picks itself): ${!vm_only_var}" >&2
      fi
      exit 1
    fi
    if [ "$rig_kind" = mac ] && [ -n "${!budget_var:-}" ]; then
      echo "SMOKE_FAIL: ${flag_decl%% *} runs on g815 only: ${!budget_var}" >&2
      exit 1
    fi
  done
  system_bus_dir="$shot_dir/system-bus"
  mkdir -p "$system_bus_dir"
  cat > "$system_bus_dir/system.conf" <<EOF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>unix:path=$system_bus_dir/socket</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF
  dbus-daemon --config-file="$system_bus_dir/system.conf" --nofork --nopidfile > "$system_bus_dir/daemon.log" 2>&1 &
  system_bus_pid=$!
  for _ in $(seq 50); do
    [ -S "$system_bus_dir/socket" ] && break
    sleep 0.1
  done
  if [ ! -S "$system_bus_dir/socket" ]; then
    echo "SMOKE_FAIL: the private system bus never came up: $(cat "$system_bus_dir/daemon.log")" >&2
    exit 1
  fi
  export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$system_bus_dir/socket"
  echo "system bus: private ($DBUS_SYSTEM_BUS_ADDRESS)"
fi

# D-Bus isolation check (see the header): captured now, compared against the
# same query once the session has torn down.
host_notifications_owner() {
  # `|| true`: busctl exits 1 with ENXIO when the name has no owner at all
  # (the VM rig's normal answer, it has no desktop bus owner). That is a
  # legitimate reply, not a connectivity failure, so it must not trip
  # pipefail here.
  busctl --user status org.freedesktop.Notifications 2>/dev/null | sed -n 's/^PID=//p' || true
}
host_notifications_owner_before=$(host_notifications_owner)

# A leg that cannot share the single session below takes the run over here,
# with the build done, the binaries resolved and the bus baseline captured,
# and exits itself: --screensaver-gif pins screensaver.effect through the
# settings fixture, which a session reads at startup, so recording five
# effects means five sessions.
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_takeover" >/dev/null; then "leg_${leg_name}_takeover"; fi
done

shot_path="$shot_dir/smoke.png"
shell_log_path="$shot_dir/shell.log"
cfg=$wm_config_path

# Isolated HOME for the Hyprland process and everything it spawns, see the
# host-session safety note in the header.
mkdir -p "$iso_home/.config/formalshell" "$iso_home/.local/share/applications" \
  "$iso_home/.local/share/formalshell/calendar"
# XDG_DATA_DIRS is that home alone (session_env), and the Vulkan loader
# finds the distro's drivers only under it: their manifests come along, the
# desktop entries stay the fixtures'.
if [ -d /usr/share/vulkan ]; then
  ln -s /usr/share/vulkan "$iso_home/.local/share/vulkan"
fi

for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_fixture" >/dev/null; then "leg_${leg_name}_fixture"; fi
done

# The top-left corner opens the overview by default, and most legs park the
# pointer there to start their relative moves from a known place: it is off
# unless a leg pins `hotCorners` or deletes this one.
cat > "$settings_path" <<EOF
{"calendar": {"icsDir": "$iso_home/.local/share/formalshell/calendar"}, "location": {"latitude": 52.52, "longitude": 13.41}, "nightlight": {"schedule": "off"}, "hotCorners": {"topLeft": "none"}}
EOF
if [ ${#settings_pins[@]} -gt 0 ]; then
  need_bin jq
  pins=$(printf '%s | ' "${settings_pins[@]}")
  "$jq_bin" -c "${pins% | }" "$settings_path" > "$shot_dir/settings.pinned.json" \
    || { echo "SMOKE_FAIL: the settings pins (${pins% | }) did not apply" >&2; exit 1; }
  mv "$shot_dir/settings.pinned.json" "$settings_path"
fi

# The calendar leg's own events, dated at run time so the fixture never goes
# stale: --panel calendar's screenshot then proves real events render (the
# dot on today's day cell, the rows under the TODAY label) rather than just
# that the grid draws. Three of them, one all-day and two timed, since the
# rows sort all-day first and the rest chronologically and only a timed one
# prints a time column. Fixed hours rather than offsets from the run's own
# clock: an "in progress" window computed at run time would cross midnight
# on a late run and drop off today entirely. No other leg reads this file.
today_ics=$(date -u +%Y%m%d)
cat > "$iso_home/.local/share/formalshell/calendar/smoke-fixture.ics" <<EOF
BEGIN:VCALENDAR
BEGIN:VEVENT
UID:smoke-fixture-1
SUMMARY:Smoke fixture event
DTSTART;VALUE=DATE:$today_ics
END:VEVENT
BEGIN:VEVENT
UID:smoke-fixture-2
SUMMARY:Smoke fixture standup
DTSTART:${today_ics}T091500
DTEND:${today_ics}T094500
END:VEVENT
BEGIN:VEVENT
UID:smoke-fixture-3
SUMMARY:Smoke fixture review
DTSTART:${today_ics}T143000
DTEND:${today_ics}T160000
END:VEVENT
END:VCALENDAR
EOF

# The fixture window's app id resolves against this entry, so ActiveWindow
# renders a real display name and a real themed icon rather than whatever
# the machine running the rig happens to have installed.
if $fixture_window_mode; then
  cat > "$iso_home/.local/share/applications/formalshell-smoke-iconic.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Iconic Test App
Exec=true
Icon=formalshell-smoke
EOF
  mkdir -p "$iso_home/.local/share/icons/hicolor/48x48/apps"
  $convert_bin -size 48x48 xc:'#CE5D97' "$iso_home/.local/share/icons/hicolor/48x48/apps/formalshell-smoke.png"
  # QIconLoader enumerates no directories at all without an index.theme, so
  # a bare PNG in the right place still resolves to no icon.
  cat > "$iso_home/.local/share/icons/hicolor/index.theme" <<'EOF'
[Icon Theme]
Name=Hicolor
Comment=Fallback icon theme
Directories=48x48/apps

[48x48/apps]
Size=48
Context=Applications
Type=Threshold
EOF
fi

# The shell's own wire traffic, for a leg that has to assert on what the
# shell said rather than on what the screen shows: a layer surface's
# exclusive zone is committed once and never read back, so a wrong one is
# invisible in a screenshot and in `hyprctl layers` alike (frame.sh). Opt-in
# per leg because it is a protocol dump: `leg_<n>_wayland_debug=1`.
wayland_debug_line=""
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  wayland_debug_var="leg_${leg_name}_wayland_debug"
  if [ "${!wayland_debug_var:-0}" = 1 ]; then wayland_debug_line="export WAYLAND_DEBUG=1"; fi
done

shell_start_script="$shot_dir/shell-start.sh"
shell_launcher=""
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_shell" >/dev/null; then shell_launcher="leg_${leg_name}_shell"; fi
done
shell_bin="$PWD/result/bin/formalshell"
# FS_CPU_QUOTA=25% runs the shell alone under a CPU quota, in a transient
# user scope of its own, so a fast machine stands in for e1504g's N305 in
# power saver. systemd-run reaches the user manager over its private socket,
# never the session's own bus. The scope is stopped after the session, and
# its name puts it under dev/scoped-run.sh's sweep of leftover fs-run-*.
shell_prefix=""
shell_unit=""
if [ -n "${FS_CPU_QUOTA:-}" ]; then
  shell_unit="fs-run-shell-$$"
  shell_prefix="systemd-run --user --scope --quiet --collect --unit=$shell_unit -p CPUQuota=$FS_CPU_QUOTA -p CPUQuotaPeriodSec=${FS_CPU_QUOTA_PERIOD:-100ms} -p RuntimeMaxSec=2h --"
  echo "shell cpu quota: $FS_CPU_QUOTA per ${FS_CPU_QUOTA_PERIOD:-100ms}"
fi
# FS_TRACE: the shell logs every commit, which the budget legs read.
# FS_STALE_DIR: where `debug staleAudit` writes its stale crops.
shell_prefix="env FS_TRACE=1 FS_STALE_DIR=$shot_dir/stale${shell_env:+ $shell_env}${shell_prefix:+ $shell_prefix}"
if [ -n "$shell_launcher" ]; then
  "$shell_launcher" "$shell_start_script"
else
write_script "$shell_start_script" <<EOF
#!/usr/bin/env bash
# LIBGL_ALWAYS_SOFTWARE: on the vkms card the compositor advertises dmabuf
# with a main device Mesa cannot open for a client ("failed to get driver
# name for fd -1"), and a client's EGL init fails on it. Forcing the
# software driver keeps the shell and its children on the wl_shm/llvmpipe
# path they render on anyway. Scoped to this process: Hyprland's
# own EGL runs on gbm over that same card and must keep doing so. Mesa's
# Vulkan device-select layer reads it too and then lists llvmpipe alone, so
# a nested session, whose main device is a real render node, leaves it out
# and the shell's GPU path finds the GPU (--render).
if [ "$session_mode" = vkms ]; then
  export LIBGL_ALWAYS_SOFTWARE=1
fi
export RUST_BACKTRACE=1
# Captured, not discarded: a shell that dies at startup would otherwise
# fail every assertion below with no way to see why.
# Backgrounded rather than exec'd so the shell's pid lands in a file the
# screenshot script reads for its memory sample; the wrapper execs the
# binary in place, so the pid stays the shell's own.
$wayland_debug_line
$shell_prefix "$shell_bin" > "$shell_log_path" 2>&1 &
echo \$! > "$shot_dir/shell.pid"
wait
EOF
fi

# The output the session really got. The monitor rule above is a request: a
# nested Hyprland's output follows the size its parent gives the window, so
# a leg cropping frames reads these rather than the mode asked. Sampled once the
# desktop has arrived, the parent having configured the window by then, and
# again at teardown: a parent that resized the window mid-run leaves frames
# of two sizes, which no crop can read.
output_json_path="$shot_dir/output.json"
output_end_json_path="$shot_dir/output-end.json"

{
  wm_base_config
  # g815's headless parent holds a virtual pointer for the nested session
  # (formalshell-rig-pointer in the spec). The mac rig's vkms session has no
  # input device at all, so its seat offers no wl_pointer until one exists;
  # this one lives until the session's scope is torn down.
  if [ "$rig_kind" = mac ]; then
    wm_exec_once "python3 $script_dir/vpointer.py wait 86400000"
  fi
  # Neither rig's parent gives the nested seat a keyboard, and with none
  # Hyprland focuses no window's keyboard, which a game's pointer lock waits on.
  wm_exec_once "python3 $script_dir/vkeyboard.py"
  wm_exec_once "bash $shell_start_script"
} > "$cfg"

# No stale pixels (`debug staleAudit`, surface/audit.rs): every frame any
# surface commits between start and stop is checked against the same scene
# drawn whole, so a partial redraw leaving a pixel behind fails the run
# with the first stale box cropped (buffer over full draw) under
# $shot_dir/stale. The two halves go into a drive script as lines:
# `$(stale_audit_start)`, the moves, a settle, `$(stale_audit_stop <label>)`;
# the leg's assert then calls `stale_audit_assert <label>`.
stale_audit_start() { echo "$ipc call debug staleAudit start > /dev/null 2>&1"; }
stale_audit_stop() { echo "$ipc call debug staleAudit stop > $shot_dir/stale-$1.json 2>&1"; }
stale_audit_assert() {
  local report="$shot_dir/stale-$1.json"
  [ -s "$report" ] || fail "stale-audit: $1: no report"
  "$jq_bin" -e '[.surfaces[].commits] | add > 0' "$report" > /dev/null 2>&1 \
    || fail "stale-audit: $1: no commit was checked: $(cat "$report")"
  local tag=${1^^}
  echo "SMOKE_STALE_${tag//-/_} $report"
  if "$jq_bin" -e '[.surfaces[] | select(.stale > 0)] | length > 0' "$report" > /dev/null 2>&1; then
    local png
    for png in $("$jq_bin" -r '.surfaces[].first.png // empty' "$report"); do echo "SMOKE_STALE_CROP $png"; done
    fail "stale-audit: $1: frames left pixels a full redraw does not draw: $("$jq_bin" -c '.surfaces | with_entries(select(.value.stale > 0)) | map_values({commits, stale, worstPx, first: .first.box, last: .last.box})' "$report")"
  fi
}

# Every leg's turn starts on an arrived desktop: the bar mapped and the
# shell's arrival veil (wayland/veil.rs) lifted off it, so no frame a leg
# takes is the veil's black. Bounded, so a run whose shell never maps a bar
# still reaches its own assertions.
arrived_script="$shot_dir/arrived.sh"
write_script "$arrived_script" <<EOF
#!/usr/bin/env bash
layer() { "$wmctl_bin" -j layers 2>/dev/null | grep -q "\"namespace\": *\"formalshell:\$1\""; }
for _ in \$(seq 1 150); do layer bar && break; sleep 0.1; done
for _ in \$(seq 1 50); do layer veil || break; sleep 0.1; done
EOF

# pixel <png> <x> <y>: one pixel of a frame as "r g b", each 0 to 255.
# patch_mean <png> [<w>x<h>+<x>+<y>]: the mean grey of a frame, or of that
# crop of it, in thousandths (0 black, 1000 white). Both in the frame's own
# pixels, a drive's and an assert's alike.
pixel() {
  "$convert_bin" "$1" -crop "1x1+$2+$3" +repage -format '%[fx:int(r*255+0.5)] %[fx:int(g*255+0.5)] %[fx:int(b*255+0.5)]' info: 2>/dev/null
}
patch_mean() {
  local crop=()
  [ -z "${2:-}" ] || crop=(-crop "$2" +repage)
  "$convert_bin" "$1" ${crop[@]+"${crop[@]}"} -colorspace Gray -format '%[fx:int(mean*1000+0.5)]' info: 2>/dev/null
}
# logical_px <n>: one logical length or offset in frame pixels, at the
# output's scale (the asked one until the session reports its own).
logical_px() {
  awk -v s="${out_scale:-1}" -v n="$1" 'BEGIN { printf "%d", n * s + (n < 0 ? -0.5 : 0.5) }'
}
# frame_logical <n>: a length found in a frame's pixels as logical ones, for
# a pointer moved onto it.
frame_logical() {
  awk -v s="${out_scale:-1}" -v n="$1" 'BEGIN { printf "%d", n / s + (n < 0 ? -0.5 : 0.5) }'
}
# patch_rgb <png> <crop>: the mean colour of that crop as "r g b", each 0 to
# 255.
patch_rgb() {
  "$convert_bin" "$1" -crop "$2" +repage -format '%[fx:int(mean.r*255+0.5)] %[fx:int(mean.g*255+0.5)] %[fx:int(mean.b*255+0.5)]\n' info: 2>/dev/null
}
# card_box <bare> <frame> <top> <threshold>: the box of everything that
# differs between two frames from row <top> down, a difference past
# <threshold> (a percentage) in any channel, as "WxH+X+Y" in the frames'
# own pixels. A trim over no difference at all answers 0x0, 1x1 or the
# whole crop depending on the ImageMagick build; a caller reads it against
# the smallest card it expects.
card_box() {
  local box w h x y
  box=$("$convert_bin" "$1" "$2" -chop "0x$3" -compose difference -composite -threshold "$4" -format '%@' info: 2>/dev/null)
  IFS='x+' read -r w h x y <<< "$box"
  [ -n "$y" ] || return 1
  echo "${w}x${h}+${x}+$((y + $3))"
}
# diff_px <a> <b> <threshold> [crop]: how many pixels of two frames, or of
# that crop of them, differ in grey by more than <threshold> (a percentage).
diff_px() {
  local crop=()
  [ -z "${4:-}" ] || crop=(-crop "$4" +repage)
  "$convert_bin" "$1" "$2" ${crop[@]+"${crop[@]}"} -alpha off -compose difference -composite \
    -colorspace Gray -threshold "$3" -format '%[fx:mean*w*h]' info: 2>/dev/null | awk '{ printf "%d", $1 + 0.5 }'
}
# colour_px <png> <hex> <fuzz> [crop]: how many pixels of a frame, or of
# that crop of it, are <hex> within <fuzz> (a percentage).
colour_px() {
  local crop=()
  [ -z "${4:-}" ] || crop=(-crop "$4" +repage)
  "$convert_bin" "$1" ${crop[@]+"${crop[@]}"} -fuzz "$3" -fill black +opaque "$2" -fill white -opaque "$2" -format '%[fx:mean*w*h]' info: 2>/dev/null | awk '{ printf "%d", $1 }'
}

# jq over `hyprctl -j layers`, which nests every surface under its monitor
# and level: `layers` all of them in one list, `layer($ns)` the ones in a
# namespace, `layer_on($o; $ns)` those on output $o, and `bar_origin` the
# bar layer's "x y". "$jq_bin" "$layers_jq"'layer("formalshell:bar") | length' <path>
layers_jq='def layers: [.[] | .levels[]?[]?]; def layer($ns): layers | map(select(.namespace == $ns)); def layer_on($o; $ns): [.[$o].levels[]?[]? | select(.namespace == $ns)]; def bar_origin: layer("formalshell:bar") | first | "\(.x) \(.y)";'

# The drive library: what drives share, sourced by each (wm_exec_once).
# The run's paths and every resolved *_bin first, read when a function runs,
# so a function needing a tool needs it in the leg's leg_<n>_needs.
{
  echo '# shellcheck shell=bash'
  echo '# Written per run by dev/smoke.sh; dev/smoke.d/README.md has the contract.'
  for lib_var in shot_dir iso_home settings_path rig_password pw_modules_path out_scale out_w out_h layers_jq $(compgen -v | grep '_bin$'); do
    printf '%s=%q\n' "$lib_var" "${!lib_var}"
  done
  printf 'formalshell_ipc=%q\n' "$PWD/result/bin/formalshell-ipc"
  declare -f pw_load_module pw_unload_modules pixel patch_mean patch_rgb flat_wallpaper card_box diff_px colour_px logical_px frame_logical
  cat <<'LIB'
# call <target> <fn> [args...]: the shell's IPC, as `$ipc call`.
call() { "$formalshell_ipc" call "$@"; }
# status <target> <path>: `<target> status` saved to <path>.
status() { call "$1" status > "$2" 2>&1; }
# shoot <path> [grim args...]: one frame, or with -g <box> or -o <output>
# part of one.
shoot() { "$grim_bin" "${@:2}" "$1" > /dev/null 2>&1; }
# burst <prefix> <frames> [gap seconds] [grim args...]: frames back to back
# as <prefix>-1.png on.
burst() {
  local prefix=$1 frames=$2 gap=${3:-0} i
  for i in $(seq 1 "$frames"); do
    "$grim_bin" "${@:4}" "$prefix-$i.png" > /dev/null 2>&1
    [ "$gap" = 0 ] || sleep "$gap"
  done
}
# park [x y]: the pointer into the top-left corner, then x y on from it in
# logical pixels.
park() {
  "$wlrctl_bin" pointer move -8000 -8000 > /dev/null 2>&1
  [ $# -lt 2 ] || "$wlrctl_bin" pointer move "$1" "$2" > /dev/null 2>&1
}
# electron_keyring: an unlocked keyring on the run's session bus, its
# sockets in the run's own dir. A Chromium app that finds none starts
# gnome-keyring over the bus, whose "Authentication required" prompt takes
# the keyboard from the app. The apps also run with --password-store=basic.
electron_keyring() {
  mkdir -p -m 700 "$shot_dir/electron-keyring"
  printf '' | "$gnome_keyring_daemon_bin" --replace --unlock --components=secrets -d -C "$shot_dir/electron-keyring" > /dev/null 2>&1 || true
}
# click [button]: a real click where the pointer is, left by default.
click() { "$wlrctl_bin" pointer click "${1:-left}" > /dev/null 2>&1; }
# row_index <path> <id>: the launcher row <id>'s index in `menu status`,
# saved to <path>, once it lists it (10s at most), or nothing.
row_index() {
  local i idx=""
  for i in $(seq 1 20); do
    call menu status > "$1" 2>&1
    idx=$("$jq_bin" -r --arg id "$2" '.ids | index($id) // empty' "$1" 2>/dev/null)
    [ -n "$idx" ] && break
    sleep 0.5
  done
  echo "$idx"
}
# until_jq <seconds> <path> <jq claim> <command...>: the command's output
# into <path> until the claim holds on it; non-zero once <seconds> are up.
until_jq() {
  local end=$((SECONDS + $1)) path=$2 claim=$3
  shift 3
  while :; do
    "$@" > "$path" 2>&1
    "$jq_bin" -e "$claim" "$path" > /dev/null 2>&1 && return 0
    [ "$SECONDS" -lt "$end" ] || return 1
    sleep 0.5
  done
}
# until_settled [surface...]: until `debug dump`'s `animating` names none
# of the surfaces (any surface, with none named), 20s at most; the dump
# in $shot_dir/settled-<pid>.json. A surface counts from its making until
# a frame commits with no next one asked for but a loop's (a panel's
# pulse or travelling chevrons), so a card just asked for reads as moving
# before its first frame.
until_settled() {
  local claim='.animating == []' s
  if [ $# -gt 0 ]; then
    claim='all(.animating[]; true'
    for s in "$@"; do claim+=" and . != \"$s\""; done
    claim+=')'
  fi
  until_jq 20 "$shot_dir/settled-$$.json" "$claim" call debug dump
}
# until_wallpaper <path> [mode]: until the desktop shows <path> and the
# live palette was made from it, for the mode in effect or <mode>, 60s at
# most (matugen's own timeout); `theme status` in
# $shot_dir/wallpaper-<pid>.json. The crossfade may still run: until_settled.
until_wallpaper() {
  local mode=${2:+\"$2\"}
  until_jq 60 "$shot_dir/wallpaper-$$.json" ".desktop == \"$1\" and .palette.wallpaper == \"$1\" and .palette.mode == ${mode:-.mode}${mode:+ and .mode == $mode}" call theme status
}
# walk_to <target> <cursor jq> <id> <trace> [key jq]: real keys until
# `<target> status`'s cursor reads <id>, every cursor passed appended to
# <trace> and the last status in <trace>.json. The key is Down, or what
# <key jq> makes of the status with $at and $to bound.
walk_to() {
  local target=$1 cursor=$2 to=$3 trace=$4 key_jq=${5:-'"Down"'} n at key
  : > "$trace"
  for n in $(seq 1 16); do
    call "$target" status > "$trace.json" 2>/dev/null
    at=$("$jq_bin" -r "$cursor // \"\"" "$trace.json" 2>/dev/null)
    echo "$at" >> "$trace"
    [ "$at" = "$to" ] && return 0
    key=$("$jq_bin" -r --arg at "$at" --arg to "$to" "$key_jq" "$trace.json" 2>/dev/null)
    "$wtype_bin" -k "${key:-Down}"
    sleep 0.3
  done
  return 1
}
# spawn_foot <app id> [exec rules] [title]: a foot window through the
# compositor, so it is tracked from the moment it maps; the rules are
# hl.exec_cmd's (`{ workspace = '2 silent' }`).
spawn_foot() {
  local rules=${2:+, $2} title=""
  [ -z "${3:-}" ] || title=" --title='$3'"
  "$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot_bin --app-id=$1$title sh -c 'sleep 300']==]$rules)" > /dev/null 2>&1
}
# until_window <app id> [seconds]: waits for a window of that app id to map
# (10s by default); fails once the time is up.
until_window() {
  local end=$((SECONDS + ${2:-10}))
  until "$wmctl_bin" -j clients 2>/dev/null | "$jq_bin" -e --arg c "$1" 'any(.[]; .class == $c)' > /dev/null 2>&1; do
    [ "$SECONDS" -lt "$end" ] || return 1
    sleep 0.1
  done
}
# settings_retarget <jq assignment>: settings.json as a symlink onto a new
# generation carrying the change, which home-manager's activation does and
# a write in place does not.
settings_retarget() {
  local gen
  gen=$(mktemp --suffix=.json "$shot_dir/settings-gen-XXXXXX")
  "$jq_bin" "$1" "$(readlink -f "$settings_path")" > "$gen" || return 1
  ln -sfn "$gen" "$settings_path"
}
LIB
} > "$drive_lib"

# Not a subshell: a drive function writes its own scripts, lists them
# (wm_exec_once), may register a teardown line, and prints any config
# lines (binds) it needs.
drives_list="$shot_dir/drives.list"
: > "$drives_list"
recording_drives=1
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_drive" >/dev/null; then "leg_${leg_name}_drive" >> "$cfg"; fi
done
recording_drives=""

turn_seconds="$shot_dir/turn-seconds.tsv"
: > "$turn_seconds"
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  grep -q "^$leg_name"$'\t' "$drives_list" || continue
  leg_seconds=$leg_default_seconds
  if declare -F "leg_${leg_name}_timing" >/dev/null; then "leg_${leg_name}_timing"; fi
  leg_seconds=$((leg_seconds > leg_default_seconds ? leg_seconds : leg_default_seconds))
  printf '%s\t%s\n' "$leg_name" "$leg_seconds" >> "$turn_seconds"
  session_timeout=$((session_timeout + leg_seconds))
done

# One leg's turn at a time, in leg order: the desktop arrived, then the
# leg's drive scripts started together, and the turn over once none of them
# is still running as itself. A script that execs a long-lived child (a
# player, a fixture window) has handed its process over and counts as done;
# one that exited has its status read, and a non-zero one is logged as a
# failed drive. A turn past its leg's seconds has its scripts killed and is
# logged as timed out, so the next leg still gets its turn.
# Then the run's own frame and the teardown.
drives_log="$shot_dir/drives.log"
shot_script="$shot_dir/drives.sh"
turns_lib="$shot_dir/turns.sh"
# The turn's scripts are polled together. A pid still showing the
# conductor's own command line has not exec'd its script yet.
cat > "$turns_lib" <<'EOF'
running=()
turn_end() {
  [ ${#running[@]} -gt 0 ] || return 0
  local secs deadline entry pid script cmdline state status left
  local -A settled=()
  secs=$(awk -F '\t' -v l="$turn" '$1 == l { print $2 }' "$turn_seconds")
  deadline=$((turn_t + ${secs:-45}))
  while :; do
    left=0
    for entry in "${running[@]}"; do
      pid=${entry%%:*}; script=${entry#*:}
      [ -z "${settled[$pid]:-}" ] || continue
      state=$(ps -o stat= -p "$pid" 2>/dev/null)
      if [ -n "$state" ] && [ "${state#Z}" = "$state" ]; then
        cmdline=$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null)
        case "$cmdline" in
          *"$script"*|*"$shot_script"*|"") left=1 ;;
          *) settled[$pid]=handed ;;
        esac
        continue
      fi
      wait "$pid"; status=$?
      settled[$pid]=exited
      [ "$status" = 0 ] || echo "drive $turn fail $script exit $status" >> "$drives_log"
    done
    [ "$left" = 1 ] || break
    if [ "$SECONDS" -ge "$deadline" ]; then
      for entry in "${running[@]}"; do
        pid=${entry%%:*}; script=${entry#*:}
        [ -z "${settled[$pid]:-}" ] || continue
        echo "drive $turn timeout $script after ${secs:-45}s" >> "$drives_log"
        pkill -KILL -P "$pid" 2>/dev/null
        kill -KILL "$pid" 2>/dev/null
        wait "$pid" 2>/dev/null
      done
      break
    fi
    sleep 0.2
  done
  running=()
}
EOF
write_script "$shot_script" <<EOF
#!/usr/bin/env bash
. "$drive_lib"
bash "$arrived_script"
"$wmctl_bin" monitors -j > "$output_json_path" 2>&1
if $fixture_window_mode; then
  spawn_foot formalshell-smoke-iconic "" "formalshell smoke session"
  until_window formalshell-smoke-iconic
fi
drives_log="$drives_log" turn_seconds="$turn_seconds" shot_script="$shot_script"
. "$turns_lib"
turn=""
while IFS=\$'\\t' read -r leg cmd; do
  if [ "\$leg" != "\$turn" ]; then
    turn_end
    [ -z "\$turn" ] || echo "drive \$turn end \$SECONDS" >> "$drives_log"
    bash "$arrived_script"
    echo "drive \$leg start \$SECONDS" >> "$drives_log"
    turn=\$leg turn_t=\$SECONDS
  fi
  BASH_ENV="$drive_lib" \$cmd &
  running+=("\$!:\$(grep -oE '[^ ]+\\.(sh|py)' <<< "\$cmd" | tail -1)")
done < "$drives_list"
[ -z "\$turn" ] || turn_end
[ -z "\$turn" ] || echo "drive \$turn end \$SECONDS" >> "$drives_log"
"$grim_bin" "$shot_path" > "$shot_dir/grim.log" 2>&1
# The host user manager's environment while the session is still up, for
# the check after it that nothing in the run wrote to it.
systemctl --user show-environment > "$host_env_mid_path" 2>/dev/null
# Memory sample of the shell at the end of the run, once every leg has
# driven what it drives: RSS, the number a memory regression shows up in
# first.
if shell_pid=\$(cat "$shot_dir/shell.pid" 2>/dev/null) && [ -r "/proc/\$shell_pid/status" ]; then
  rss_kb=\$(awk '/^VmRSS/{print \$2}' "/proc/\$shell_pid/status")
  echo "SMOKE_MEM rss_kb=\$rss_kb" > "$shot_dir/mem.txt"
  # Every process under the shell right now, for the teardown's check that
  # none of them outlives it.
  ps -eo pid=,ppid=,args= | awk -v root="\$shell_pid" '
    { parent[\$1] = \$2; line[\$1] = \$0 }
    END { for (p in parent) { q = parent[p]; while (q != "" && q != root && q > 1) q = parent[q]; if (q == root) print line[p] } }' \
    > "$shot_dir/shell-children.txt"
fi
"$wmctl_bin" monitors -j > "$output_end_json_path" 2>&1
$fixture_cleanup
pw_unload_modules
$(wm_exit_line)
EOF
wm_exec_once "bash $shot_script" >> "$cfg"
wm_config_tail >> "$cfg"

# The systemctl shim keeps the nested compositor off the user manager it
# shares with the host session (see host_env_names). The restore only runs
# at exit, and a home-manager activation during a run restarted e1504g's
# live formalshell.service onto the nested display, which took it down with
# the session (2026-10-09).
session_env=(
  "PATH=$sd_shim_dir:$PATH"
  "HOME=$iso_home"
  "XDG_CONFIG_HOME=$iso_home/.config"
  "XDG_STATE_HOME=$iso_home/.local/state"
  "XDG_DATA_HOME=$iso_home/.local/share"
  "XDG_DATA_DIRS=$iso_home/.local/share${session_data_dirs:+:$session_data_dirs}"
  "XDG_CACHE_HOME=$iso_home/.cache"
  # A command over ssh on an Arch host gets no LANG (only a login shell's
  # profile reads locale.conf), and foot then prints its C-locale warning
  # into the window --capture-text reads.
  "LC_ALL=C.UTF-8"
)
if [ "$session_mode" = "nested" ]; then
  session_env+=("WAYLAND_DISPLAY=$wayland_display")
else
  # Unset, not empty: aquamarine reads WAYLAND_DISPLAY's presence, and an
  # empty value still sends it down the wayland backend, which then fails
  # to connect at all.
  unset WAYLAND_DISPLAY
fi
wm_session_env

echo "session mode: $session_mode${vkms_device:+ ($vkms_device)}"

# A stuck session would sit on the card (or on the host's screen)
# indefinitely, and wm_command's timeout only reaches the pid it started: and behind a capability wrapper (NixOS's
# /run/wrappers/bin/Hyprland) the real compositor outlived it, reparented
# to pid 1 (e1504g, 2026-10-07). So the whole session runs in a transient user
# scope of its own and is torn down as a cgroup: every process in it gets
# SIGTERM, then SIGKILL five seconds on, wherever it was reparented to.
# systemd-run reaches the user manager over its private socket, never the
# session bus. Its fs-run- name puts a leftover under dev/scoped-run.sh's
# sweep.
wm_unit="fs-run-wm-$$"
session_scope=()
if systemd-run --user --scope --quiet --collect --unit="$wm_unit-probe" true > /dev/null 2>&1; then
  session_scope=(systemd-run --user --scope --quiet --collect --unit="$wm_unit"
    -p TimeoutStopSec=5 -p RuntimeMaxSec=$((session_timeout + 60)) --)
fi
wm_status=0
wm_command "$session_timeout"
for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_session" >/dev/null; then "leg_${leg_name}_session"; fi
done
env "${session_env[@]}" ${session_scope[@]+"${session_scope[@]}"} dbus-run-session -- \
  "${wm_cmd[@]}" > "$wm_log_path" 2>&1 || wm_status=$?
# The shell goes with its compositor and takes every child it started with
# it; read before the scopes below are stopped, which would kill them all
# regardless.
orphans=""
if [ -s "$shot_dir/shell-children.txt" ]; then
  for _ in $(seq 30); do
    orphans=$(while read -r pid _ args; do
      if [ -r "/proc/$pid/cmdline" ] && [ "$(tr '\0' ' ' < "/proc/$pid/cmdline" | sed 's/ $//')" = "$args" ]; then echo "$pid $args"; fi
    done < "$shot_dir/shell-children.txt")
    [ -z "$orphans" ] && break
    sleep 0.2
  done
fi
if [ -n "$shell_unit" ]; then systemctl --user stop "$shell_unit.scope" 2>/dev/null || true; fi
if [ ${#session_scope[@]} -gt 0 ]; then systemctl --user stop "$wm_unit.scope" 2>/dev/null || true; fi
# The pattern names this run's own files, so anything still carrying it is
# a leftover of this session, whichever way it was started.
if leftover=$(pgrep -f -- "$wm_leftover_pattern"); then
  kill -KILL $leftover 2>/dev/null || true
  echo "SMOKE_FAIL: the nested compositor outlived its session (pids $(echo $leftover)), killed" >&2
  exit 1
fi

host_notifications_owner_after=$(host_notifications_owner)
if [ "$host_notifications_owner_before" != "$host_notifications_owner_after" ]; then
  echo "SMOKE_FAIL: host org.freedesktop.Notifications owner PID changed ($host_notifications_owner_before -> $host_notifications_owner_after), the session's NotificationServer touched the host bus" >&2
  exit 1
fi

# Read before the EXIT trap's restore could hide it: the value the live
# shell would have been restarted onto mid-run. A session that never got
# to its shot fails below on its own logs.
host_wayland_mid=$(sed -n 's/^WAYLAND_DISPLAY=//p' "$host_env_mid_path" 2>/dev/null || true)
if [ -s "$host_env_mid_path" ] && [ "$host_wayland_mid" != "$host_wayland_before" ]; then
  echo "SMOKE_FAIL: host systemd user WAYLAND_DISPLAY changed mid-run ($host_wayland_before -> $host_wayland_mid), something in the session wrote the host user environment" >&2
  exit 1
fi
[ -s "$sd_shim_log" ] && sed 's/^/host env write /' "$sd_shim_log"

# Both logs, not just the compositor's: a session that came up fine with a
# shell that died at startup looks identical from the outside.
fail() {
  echo "SMOKE_FAIL: $1" >&2
  echo "--- $FS_COMPOSITOR log tail ---" >&2
  tail -20 "$wm_log_path" >&2 2>/dev/null || true
  echo "--- shell log tail ---" >&2
  tail -20 "$shell_log_path" >&2 2>/dev/null || true
  exit 1
}

# The launcher's root at rest (launcher spec §1): one column of rows under
# one heading, `Modes` while fewer than three picks resolve, then `Recent`,
# read off a `menu status` file. <status> <heading> <a jq claim on .ids>
# <what failed>.
root_rows_assert() {
  "$jq_bin" -e --arg h "$2" '.view == "rows" and .columns == 1 and .sections == [$h] and (.ids | length) > 0' "$1" > /dev/null 2>&1 \
    || fail "$4: the root at rest is not one column of rows under $2: $("$jq_bin" -c '{view, columns, sections, ids}' "$1" 2>/dev/null)"
  "$jq_bin" -e "$3" "$1" > /dev/null 2>&1 || fail "$4: $("$jq_bin" -c '.ids' "$1" 2>/dev/null)"
}

# expect_jq <path> <jq claim> <what failed> [jq excerpt]: the run fails
# unless <path> is there and the claim holds on it, quoting what it read
# (the excerpt, or the whole file, cut at 800 characters).
expect_jq() {
  [ -s "$1" ] || fail "$3: no $1"
  "$jq_bin" -e "$2" "$1" > /dev/null 2>&1 \
    || fail "$3, got $( ("$jq_bin" -c "${4:-.}" "$1" 2>/dev/null || cat "$1") | head -c 800)"
}

# One card's frame against the panel language (dev/panel-language.py), the
# same claims for every panel and settings page: <name> <png> <card rect
# json> <header yes|no> <the dump carrying panelSpace> <inset|rowInset>.
# Every frame is read before panel_language_verdict fails the run, so one
# bad page does not hide the next.
# jq's `geometry`: a logical box off the shell's own status or dump as
# the crop of the same pixels in a frame grim took at the output's scale
# ($s, out_scale, read before any leg asserts), rounded out to whole
# pixels. `scaled_jq` is jq with $s bound: scaled_jq -r "$geometry_jq .cardBox | geometry".
geometry_jq='def geometry: (.x * $s | floor) as $x | (.y * $s | floor) as $y | "\(((.x + .width) * $s | ceil) - $x)x\(((.y + .height) * $s | ceil) - $y)+\($x)+\($y)";'
scaled_jq() {
  "$jq_bin" --argjson s "${out_scale:-1}" "$@"
}
# A probe with no shell rect to read: a box in logical pixels as the crop
# of the same pixels in a frame, logical_box <w> <h> <x> <y>; logical_px
# above converts one length.
logical_box() {
  scaled_jq -nr --argjson w "$1" --argjson h "$2" --argjson x "$3" --argjson y "$4" "$geometry_jq"'{x: $x, y: $y, width: $w, height: $h} | geometry'
}

panel_language_failures=""
panel_language_assert() {
  local inset row row_inset out status=0
  need_bin pil
  inset=$("$jq_bin" -r ".panelSpace.$6 // empty" "$5" 2>/dev/null)
  [ -n "$inset" ] || fail "panel-language: $1: no panelSpace in $5"
  [ -s "$2" ] || fail "panel-language: $1: no frame $2"
  row=$("$jq_bin" -r '.panelSpace.row // 40' "$5" 2>/dev/null)
  row_inset=$("$jq_bin" -r '.panelSpace.rowInset' "$5" 2>/dev/null)
  out=$("$python3_bin" "$PWD/dev/panel-language.py" "$2" "$3" "$4" "${inset%.*}" "$1" "${row%.*}" "${FS_SMOKE_SCALE:-1}" "$row_inset" 2>&1) || status=$?
  echo "$out"
  if [ "$status" -ne 0 ]; then
    echo "SMOKE_PANEL_LANGUAGE_FRAME $2 $3"
    panel_language_failures+="$1 exited $status: $( (grep -E 'FAIL|Error' <<< "$out" || tail -1 <<< "$out") | head -3 | tr '\n' ' ')"
  fi
}
panel_language_verdict() {
  [ -z "$panel_language_failures" ] || fail "panel-language: $panel_language_failures"
}

# timeout's own exit (137 once its SIGKILL went too): the session never
# reached drives.sh's exit, so the drive still running was cut short.
case $wm_status in
  124 | 137) fail "the session ran past its ${session_timeout}s and was killed (exit $wm_status)" ;;
  0) ;;
  *) echo "$FS_COMPOSITOR exited $wm_status" ;;
esac

if [ -n "$orphans" ]; then
  fail "the shell left children running after it was gone: $(echo "$orphans" | tr "\n" ";")"
fi

# Printed ahead of the asserts so a failing leg still reports what the
# shell weighed at the end of its run, and when each leg's turn ran (seconds
# into the session's own start).
if [ -f "$shot_dir/mem.txt" ]; then
  cat "$shot_dir/mem.txt"
fi
[ -s "$drives_log" ] && cat "$drives_log"
drive_faults=$(grep -E '^drive [^ ]+ (fail|timeout) ' "$drives_log" 2>/dev/null || true)
[ -z "$drive_faults" ] || fail "a drive failed or ran past its leg's seconds: $(tr '\n' ';' <<< "$drive_faults")"

# out_w and out_h are the output's size in the pixels grim captures,
# out_scale its scale; every crop and probe a leg takes is cut from them.
need_bin jq
if ! read -r out_w out_h out_scale < <("$jq_bin" -r '.[0] | "\(.width) \(.height) \(.scale)"' "$output_json_path" 2>/dev/null) \
  || ! [[ "$out_w" =~ ^[0-9]+$ && "$out_h" =~ ^[0-9]+$ ]]; then
  fail "could not read the session's output size: $(cat "$output_json_path" 2>/dev/null)"
fi
export out_w out_h out_scale
echo "SMOKE_OUTPUT ${out_w}x${out_h} scale=$out_scale"
output_end=$("$jq_bin" -r '.[0] | "\(.width) \(.height) \(.scale)"' "$output_end_json_path" 2>/dev/null || true)
if [ -n "$output_end" ] && [ "$output_end" != "$out_w $out_h $out_scale" ]; then
  fail "the output changed size mid-run: $out_w $out_h $out_scale at start, $output_end at teardown"
fi

for leg_name in ${active_legs[@]+"${active_legs[@]}"}; do
  if declare -F "leg_${leg_name}_assert" >/dev/null; then "leg_${leg_name}_assert"; fi
done

# Every launcher status a leg saved with a token drawn, whatever level put
# it there: the token's vertical centre on the field band's within 1px. The
# boxes are the last frame's, so a read taken before a new view's first
# frame carries no token box and is not counted.
token_reads=0
token_files=$(grep -rl --include='*.json' '"tokenBox"' "$shot_dir" 2>/dev/null || true)
[ -z "$token_files" ] || need_bin jq
while IFS= read -r f; do
  [ -n "$f" ] || continue
  off=$("$jq_bin" -r 'select(type == "object" and .isOpen == true and .tokenBox != null) | if .fieldBox then (.tokenBox.y + .tokenBox.height / 2) - (.fieldBox.y + .fieldBox.height / 2) else "missing" end' "$f" 2>/dev/null) || continue
  [ -n "$off" ] || continue
  token_reads=$((token_reads + 1))
  [ "$off" != missing ] || fail "launcher token: $(basename "$f") drew a token with no field band"
  awk -v o="$off" 'BEGIN { exit !(o <= 1 && o >= -1) }' \
    || fail "launcher token: ${off}px off the field band's centre in $(basename "$f")"
done <<< "$token_files"
[ "$token_reads" -eq 0 ] || printf "\nSMOKE_LAUNCHER_TOKEN centred in the field band in %s status reads\n" "$token_reads"

# The shell logs every commit it makes, which is the evidence that a
# strip at rest commits nothing.
grep -E '^(start|commit|exit|ipc|text:|hyprland:|event loop:) ' "$shell_log_path" 2>/dev/null || true
for frame in "$shot_dir"/rs-*.png; do
  [ -f "$frame" ] || continue
  name=$(basename "$frame" .png | tr 'a-z-' 'A-Z_')
  echo "SMOKE_${name} $frame"
done

if [ -f "$shot_path" ]; then
  echo "SMOKE_OK $shot_path"
else
  fail "no screenshot produced"
fi
