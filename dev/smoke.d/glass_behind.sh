# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154  # dev/smoke.sh reads leg_* and supplies shot_dir, the *_bin paths and fail()
# --glass-behind: every translucent card blurring what is behind it, or
# opaque. The rig boots with no layer rules and blur off; this leg loads
# the shipped docs/examples/hyprland/formalshell.lua rules (`chrome.blur`
# true) and turns blur on, so the run reads the config the owner installs.
# A foot window full of high-contrast text covers the output, and the
# launcher, the audio panel, the notification centre, the volume OSD, the
# switcher and a sticky toast are each photographed open over it, then
# again over a flat wallpaper with the window moved to workspace 2, and
# once with nothing open in both states.
#
# What a card lets through is the difference between its two frames
# (text minus bare), set against the same difference with nothing open:
# its edge energy inside the card over the text's own. A card with
# nothing blurred behind it shows the text crisp at 1 - surfaceOpacity
# (0.15 of it); a blurred or opaque one shows next to none. The card is
# the launcher's rect off `debug dump` (its scrim covers the output), and
# for the rest the pixels its bare frame changes against the bare frame
# with nothing open, eroded past its border and casts, less its own
# content's edges.
#
# The shell publishes each card as its surface's blur region
# (ext-background-effect-v1, `blurRegions` in `debug dump`): the launcher's
# rects no wider or taller than its card (none for the popover, whose look
# is opaque on subsurfaces), its scrims' empty, and the
# shown toast's and the bar's non-empty.
#
# No halo either: a card's casts lie outside that region, so
# a band 8px outside each card shows the text as sharp as the frame with
# nothing open, its edge energy over its own contrast at least 0.8 of
# that frame's (the cast darkens the band, which the contrast takes out;
# a blurred band keeps its contrast and loses its edges).
#
# Ridden by `--no-morph` it reads the popover cards, which draw their look
# on viewport-cropped subsurfaces Hyprland 0.56 never blurs under; by
# `--light` the light cards, over a dark wallpaper rather than a bright
# one. FS_SMOKE_SCALE=1.25 runs it at g815's laptop panel scale.
leg_glass_behind_flag="--glass-behind"
leg_glass_behind_order=239
leg_glass_behind_compositors="hyprland shoji"
leg_glass_behind_claims="wallpaper hyprland.blur launcher=shared panel=shared toasts=shared"
leg_glass_behind_needs="jq convert foot python3 notify-send"

glass_behind_bright="$shot_dir/glass-behind-bright.png"
glass_behind_dark="$shot_dir/glass-behind-dark.png"
glass_behind_numbers="$shot_dir/glass-behind-numbers.txt"
glass_behind_surfaces="none menu panel centre osd switcher toast"

leg_glass_behind_fixture() {
  flat_wallpaper "$glass_behind_bright" '#d0d0d0'
  flat_wallpaper "$glass_behind_dark" '#202020'
}

leg_glass_behind_timing() {
  leg_timing 90
}

leg_glass_behind_drive() {
  wm_shipped_blur
  local script="$shot_dir/glass-behind-drive.sh"
  write_script "$script" <<EOF
#!/usr/bin/env bash
# shown <frame> <empty>: the frame holds a card, 1000 pixels at least that
# stand apart from <empty>, the phase's frame with nothing open. The bar's
# clock can tick between the two, so a plain difference is no proof.
shown() {
  "$python3_bin" -c 'import sys
from PIL import Image, ImageChops
a, b = (Image.open(p).convert("L") for p in sys.argv[1:3])
sys.exit(0 if ImageChops.difference(a, b).point(lambda v: 255 if v > 80 else 0).histogram()[255] >= 1000 else 1)' "\$1" "\$2"
}
# steady <path> <empty> [hold...]: the frame once three in a row match and it
# is shown: the surface is in it and done moving. Two can match while a
# card is still emerging, its next commit not yet on screen, or before its
# first one is. The OSD has no settled state to wait on (its clock runs
# until it hides), so <hold> runs before each frame to keep it up.
steady() {
  local out=\$1 empty=\$2 same=0 prev="\$1.prev" next="\$1.next"
  shift 2
  rm -f "\$prev"
  for _ in \$(seq 1 30); do
    "\$@" > /dev/null 2>&1
    "$grim_bin" "\$next" > /dev/null 2>&1
    if [ -e "\$prev" ] && cmp -s "\$prev" "\$next"; then same=\$((same + 1)); else same=0; fi
    mv "\$next" "\$prev"
    if [ "\$same" -ge 2 ] && shown "\$prev" "\$empty"; then
      break
    fi
  done
  mv "\$prev" "\$out"
}
# One frame per surface, \$1 naming the phase (text or bare).
shoot() {
  local p=\$1
  "$grim_bin" "$shot_dir/glass-behind-\$p-none.png" > /dev/null 2>&1
  $ipc call menu toggle > /dev/null 2>&1
  until_settled
  $ipc call debug dump > "$shot_dir/glass-behind-\$p-menu.json" 2>&1
  steady "$shot_dir/glass-behind-\$p-menu.png" "$shot_dir/glass-behind-\$p-none.png"
  $ipc call menu toggle > /dev/null 2>&1
  until_settled
  $ipc call panel open audio > /dev/null 2>&1
  until_settled
  steady "$shot_dir/glass-behind-\$p-panel.png" "$shot_dir/glass-behind-\$p-none.png"
  $ipc call panel close > /dev/null 2>&1
  sleep 1
  $ipc call notifications showHistory > /dev/null 2>&1
  steady "$shot_dir/glass-behind-\$p-centre.png" "$shot_dir/glass-behind-\$p-none.png"
  $ipc call notifications showHistory > /dev/null 2>&1
  sleep 1
  steady "$shot_dir/glass-behind-\$p-osd.png" "$shot_dir/glass-behind-\$p-none.png" $ipc call osd volume
  $ipc call osd close > /dev/null 2>&1
  sleep 1
  $ipc call switcher next > /dev/null 2>&1
  steady "$shot_dir/glass-behind-\$p-switcher.png" "$shot_dir/glass-behind-\$p-none.png"
  $ipc call switcher cancel > /dev/null 2>&1
  sleep 1
  "$notify_send_bin" -t 0 "Glass" "A card over the text"
  until_jq 10 "$shot_dir/glass-behind-\$p-toast.json" '.toastCards | length > 0' call debug dump
  steady "$shot_dir/glass-behind-\$p-toast.png" "$shot_dir/glass-behind-\$p-none.png"
  $ipc call debug dump > "$shot_dir/glass-behind-\$p-toast-shown.json" 2>&1
  $ipc call notifications clear > /dev/null 2>&1
  sleep 1.5
}
wp="$glass_behind_bright"
$ipc call theme status 2>/dev/null | jq -e '.mode == "light"' > /dev/null && wp="$glass_behind_dark"
$ipc call wallpaper set "\$wp" > /dev/null 2>&1
"$wmctl_bin" dispatch "hl.dsp.exec_cmd([==[$foot_bin --app-id=formalshell-glass sh -c 'for i in \\\$(seq 1 3000); do printf \"WMWMWM ||| ### IIII mmmm \"; done; sleep 300']==])" > /dev/null 2>&1
sleep 6
$(wm_cover_output class:formalshell-glass)
shoot text
"$wmctl_bin" dispatch "hl.dsp.window.move({ window = \"class:formalshell-glass\", workspace = 2, follow = false })" > /dev/null 2>&1
sleep 1
shoot bare
touch "$shot_dir/glass-behind-done"
EOF
  wm_exec_once "bash $script"
}

leg_glass_behind_assert() {
  [ -e "$shot_dir/glass-behind-done" ] || fail "glass-behind: the drive never finished"
  local s p
  for s in $glass_behind_surfaces; do
    for p in text bare; do
      [ -s "$shot_dir/glass-behind-$p-$s.png" ] || fail "glass-behind: glass-behind-$p-$s.png missing or empty"
    done
  done
  for s in $glass_behind_surfaces; do
    for p in text bare; do
      echo "SMOKE_GLASS_BEHIND_$(echo "$p-$s" | tr '[:lower:]-' '[:upper:]_') $shot_dir/glass-behind-$p-$s.png"
    done
  done
  local dump="$shot_dir/glass-behind-text-menu.json"
  jq -e '.theme.blur == true and .theme.surfaceOpacity < 1' "$dump" > /dev/null \
    || fail "glass-behind: blur on did not make the cards translucent: $(jq -c '.theme | {blur, surfaceOpacity}' "$dump")"
  jq -e '.blurRegions.offered == true' "$dump" > /dev/null \
    || fail "glass-behind: the compositor offers no ext-background-effect blur"
  jq -e '(.modals[] | select(.namespace == "formalshell:menu") | .card) as $c
    | [.blurRegions.surfaces[] | select(.surface == "menu") | .rects[]] as $r
    | (if .theme.morph then $r | length > 0 else $r | length == 0 end) and all($r[]; .width <= $c.width and .height <= $c.height)
    and ([.blurRegions.surfaces[] | select(.surface | startswith("menu-scrim")) | .rects[]] | length == 0)
    and ([.blurRegions.surfaces[] | select(.surface | startswith("menu-scrim"))] | length > 0)
    and ([.blurRegions.surfaces[] | select(.surface == "bar") | .rects[]] | length > 0)' "$dump" > /dev/null \
    || fail "glass-behind: launcher blur regions wrong: $(jq -c '.blurRegions' "$dump")"
  jq -e '[.blurRegions.surfaces[] | select(.surface == "toasts") | .rects[]] | length > 0' \
    "$shot_dir/glass-behind-bare-toast-shown.json" > /dev/null \
    || fail "glass-behind: the toast column publishes no blur region: $(jq -c '.blurRegions' "$shot_dir/glass-behind-bare-toast-shown.json")"
  local box
  box=$(jq -r '.modals[] | select(.namespace == "formalshell:menu") | .card | "\(.x) \(.y) \(.width) \(.height)"' "$dump")
  [ -n "$box" ] || fail "glass-behind: no launcher card in the dump"
  # The dump's rect is in logical pixels, grim's frame in buffer pixels.
  local scale="${FS_SMOKE_SCALE:-1}"
  "$python3_bin" - "$shot_dir" "$scale" "$box" $glass_behind_surfaces > "$glass_behind_numbers" <<'PY' \
    || fail "glass-behind: $(cat "$glass_behind_numbers")"
import sys
from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageStat
d, scale, box = sys.argv[1], float(sys.argv[2]), [int(v) for v in sys.argv[3].split()]
names = sys.argv[5:]
L = lambda p, s: Image.open(f"{d}/glass-behind-{p}-{s}.png").convert("L")
t0, b0 = L("text", "none"), L("bare", "none")
raw = ImageChops.difference(t0, b0)
text = raw.filter(ImageFilter.FIND_EDGES)

def grow(m, n):
    for _ in range(n):
        m = m.filter(ImageFilter.MaxFilter(3))
    return m

def sharpness(diff, m):
    contrast = ImageStat.Stat(diff, m).mean[0]
    return ImageStat.Stat(diff.filter(ImageFilter.FIND_EDGES), m).mean[0] / contrast if contrast > 5 else None

bad = []
for s in names:
    ts, bs = L("text", s), L("bare", s)
    if s == "menu":
        x, y, w, h = (round(v * scale) for v in box)
        mask = Image.new("L", ts.size, 0)
        mask.paste(255, (x + 20, y + 20, x + w - 20, y + h - 20))
        card = Image.new("L", ts.size, 0)
        card.paste(255, (x, y, x + w, y + h))
    else:
        # Where the card covers the flat wallpaper, short of its border and
        # its casts.
        card = ImageChops.difference(bs, b0).point(lambda v: 255 if v > 80 else 0)
        mask = card.filter(ImageFilter.MinFilter(15))
    # The band from 8 to 14px outside the card, the holes its content left
    # in it filled from an output corner the card does not reach.
    near = grow(card, 8)
    w_, h_ = near.size
    seed = next(c for c in [(0, 0), (w_ - 1, 0), (0, h_ - 1), (w_ - 1, h_ - 1)] if near.getpixel(c) == 0)
    ImageDraw.floodfill(near, seed, 128)
    near = near.point(lambda v: 0 if v == 128 else 255)
    band = ImageChops.subtract(grow(near, 6), near)
    open_sharp, bare_sharp = sharpness(ImageChops.difference(ts, bs), band), sharpness(raw, band)
    if open_sharp is None or bare_sharp is None:
        print(f"{s} halo: no text in the band outside the card")
    else:
        print(f"{s} halo open={open_sharp:.3f} bare={bare_sharp:.3f} ratio={open_sharp / bare_sharp:.3f}")
        if open_sharp < 0.8 * bare_sharp:
            bad.append(f"{s}: the text round the card is blurred ({open_sharp / bare_sharp:.3f} of its sharpness)")
    # Less the card's own content, whose antialiased edges composite
    # differently over the two backgrounds whatever is behind them.
    content = bs.filter(ImageFilter.FIND_EDGES).point(lambda v: 255 if v > 16 else 0).filter(ImageFilter.MaxFilter(7))
    mask = ImageChops.subtract(mask, content)
    area = ImageStat.Stat(mask).mean[0] / 255 * mask.size[0] * mask.size[1]
    if area < 500:
        bad.append(f"{s}: no card found ({area:.0f} px)")
        continue
    leak = ImageChops.difference(ts, bs).filter(ImageFilter.FIND_EDGES)
    through = ImageStat.Stat(leak, mask).mean[0]
    behind = ImageStat.Stat(text, mask).mean[0]
    ratio = through / behind if behind else float("nan")
    print(f"{s} area={area:.0f} through={through:.2f} behind={behind:.2f} ratio={ratio:.3f}")
    if not behind > 5:
        bad.append(f"{s}: no text behind the card (edge energy {behind:.2f})")
    elif ratio > 0.06:
        bad.append(f"{s}: the text behind shows through sharp ({ratio:.3f} of it)")
print("; ".join(bad))
sys.exit(1 if bad else 0)
PY
  cat "$glass_behind_numbers"
}
