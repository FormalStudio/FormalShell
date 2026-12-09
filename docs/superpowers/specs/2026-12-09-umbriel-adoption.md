# What Umbriel and Noctalia do that Shoji and FormalShell can take

## Status (2026-12-09, end of day)

Everything below was measured on the g815; the numbers and runs are in
`wm/VERIFIED.md`. ShojiWM `formal` ends at 82c3c49a, which `wm/` pins.

- 1, rounded windows cull: done. ShojiWM ba4a2695 and 5a5f33fd (the
  fractional-scale rounding), FormalShell 79ed4dac; `culling.sh` RMSE 0 at
  1, 1.25 and 1.6.
- 2, blur: blur rects less the opaque region and the idle release, ShojiWM
  769d352e; the fused last upsample, ShojiWM ae960732 (FormalShell
  7b922337): RMSE 0 on `layers.sh` and `misc.sh`, GPU time unchanged, 5 MiB
  less resident, three passes a capture instead of four. The shared
  per-output backdrop is not taken: measured as the xray source it cut
  captures to 0.80 a frame but raised GPU time to 1.77 ms, the bar and the
  sidebar already re-blur only when the wallpaper changes, and the toast
  column over a shared wallpaper-only copy would stop blurring the windows
  under it.
- 3, the shell's blur regions: done. ShojiWM decf67d4, FormalShell 79ed4dac.
- 4, scanout and tearing reasons: done. ShojiWM d7d23307, FormalShell
  974cd457. `floatingWindow` is real: a picture-in-picture window over a
  game. 60 screencopy frames through a toast's plane to composition switch
  carry no black or stale frame.
- 5, HDR: auto on content past SDR white, ShojiWM e6eb7f3f (FormalShell
  b2438616); graded content kept in its own primaries and a fullscreen PQ
  buffer passed through at the output's levels, ShojiWM 6b0f6905: mpv's
  BT.2020 PQ source reads `primary` on the AOC with the HDR metadata blob
  the same on the plane and composited. The Reinhard shoulder is not
  taken.
- 6, refresh for virtual outputs: done. ShojiWM dd2a29ec and 8a40bf94,
  FormalShell b88bb992.
- 7, VRR: a refused mode stays off until the mode changes, ShojiWM
  efcd1266. Folding the switch into the frame commit is not taken.
- Small ones: the spring rests under half a pixel, FormalShell 8d6d6fe6
  (a tape scroll 187 frames to 129). A window on several outputs is paced by
  the fastest awake one, ShojiWM 82c3c49a, and a float placed across a seam
  enters both, FormalShell 7b922337 (240 callbacks a second across the
  DP-2 and HDMI-A-1 seam, 60 before). An occluded window already gets about
  one a second. The async flip recovery cannot loop (DP-2 reads
  `recovering` at 60 frames, none discarded). The effect frame cap is not
  taken: the smear and motion blur draw only on frames a window moves, no
  frame at rest, and a cap of their own would put them out of step with
  the window.

Corrections to the read below:

- There was never an `optimized` flag or code path in `layers[]` or
  anywhere in the core; the xray source is the only shared backdrop.
- The scanout veto under HDR was not at `tty.rs:6663`: the encode pass
  stretched tagged content over the panel's gamut, so a pass through would
  have changed its colours. 6b0f6905 fixes that first.
- Capture buffers were already reused at their exact size; there is
  nothing to round.
- Pacing already followed a window's primary output, chosen by area, not
  refresh; choosing it by refresh made a window's scale flip between
  outputs, so pacing is now separate from the primary.

Read on 2026-12-09 from Umbriel v1.0.0 (noctalia-dev/umbriel, wlroots with
`umbrielfx`, a scenefx fork) and the Noctalia shell (now a native C++ shell
with its own GLES renderer), against ShojiWM's `formal` branch and this
tree. Umbriel paths are in its repo; Shoji paths are under
`ShojiWM/src/shojiwm_lib/src`. Items marked (checked) were read in our
source by hand; the rest come from one read of each codebase and should be
confirmed at the file before work starts.

## Ranked: take these

### 1. Rounded windows give no occlusion culling (checked)

`backend/clipped_surface.rs:969` returns `OpaqueRegions::default()` for
every clipped surface, so each rounded window is transparent to the damage
tracker and everything under it is drawn. Umbriel keeps the client's opaque
region and subtracts only the four corner arcs
(`types/scene/wlr_scene.c:438-452`), dropping it whole only for a scaled
presentation with radii. Port: opaque region = client region intersected
with the clip rect, minus four `radius` squares. One file, and it pays on
every frame with stacked or overlapping windows.

### 2. Blur only where it can show, and one cached backdrop per output

Ours caches a blurred backdrop per window and per layer, recomputed when
source damage plus padding intersects it. Umbriel does three things on top:

- No blur node at all for a window whose `opaque_region` covers its box
  (`src/scene/surface_blur.cpp:45`).
- "Optimized" blur: one half-res blurred copy of the background layer per
  output, invalidated by a scene observer on real changes under it (node
  change, non-empty buffer damage, geometry), never by frame callbacks
  (`docs/design/render-performance.md:40-46`). Every optimized surface
  samples that one texture.
- The last upsample is fused into the composite draw, so no full-res
  blurred copy exists (`fx_pass.c:3455-3551`).

For us the shared per-output copy fits the bar, the sidebar column and the
toast column, which sit over the wallpaper most of the time. Modal cards
keep live blur. A per-layer `optimized` flag in `layers[]`
(`wm/core/src/settings.rs:1275`) is the config surface.

### 3. Shell publishes its blur regions instead of an alpha mask

Noctalia sets `ext_background_effect_v1` regions for its bar, dock and
toasts, rounded corners tessellated into rect strips
(`notification_toast.cpp:2541`). Shoji already honours a client's
ext-background-effect region (`ssd/mod.rs:1279`); the shell does not send
one, so formalwm runs `blur-mask.frag` over every blurred layer
(`wm/formalwm/src/layers.rs:41-50`) and Hyprland needs `ignore_alpha`.
Sending the card rects from the shell removes a per-pixel pass on shoji,
removes the `surfaceOpacity` under 0.6 limit (`docs/USAGE.md:997`), and
keeps the scrim out of the blur by construction. The shell already knows
every card rect (`debug dump`).

### 4. Typed reasons for a lost scanout or a vetoed tear, over IPC

Umbriel records why a frame fell back as an enum and prints it in
`umbriel outputs` (`wlr_scene.c:3727-3750`, `output.cpp:2262-2292`). Our
`wm/VERIFIED.md:555-561` still lists `directScanout` on a plane and tearing
as "needs the g815", read by hand off logs. A `scanout` and `tearing`
field per output in `fs-wm-proto`'s `Output`, each a reason string or
`active`, makes `hostscanout.sh` a one-line read and lets a smoke leg
assert it. It also gives the shell a way to show "a toast is costing this
game its plane".

### 5. HDR auto that a game can actually start (checked)

`protocols/color_management.rs:252` advertises PQ and BT.2020 only while
the HDR gate is on, and our `auto` waits for a fullscreen PQ window. A
client that only offers HDR when the compositor advertises it never shows
PQ, so `auto` never fires. Umbriel's `auto` advertises PQ while the output
is still SDR and switches when a mapped fullscreen surface carries MaxCLL
above its reference white (`docs/design/automatic-hdr.md`), which keeps a
browser tagging PQ from flipping the monitor. Two more from the same area:

- A fullscreen PQ buffer matching the output scans out directly. Ours
  disables scanout whenever the encode pass is active (`tty.rs:6663`).
- HDR content on an SDR output gets a Reinhard shoulder above linear 0.8
  (`shaders/tex.frag:144`).

### 6. Virtual outputs with a refresh rate (checked)

`headless_output.rs:20` fixes headless outputs at 60 Hz.
`umbriel output-create NAME WxH@Hz` takes the mode, and the mode paces the
frames. `outputs.create` in `fs-wm-proto` needs a `refresh` field for
Sunshine or Moonlight at 120. Umbriel's `umbriel-capture-scale-v1`
(capture client asks for a downscaled window) is the same idea our
switcher and overview thumbnails would use; worth a look, not urgent.

### 7. VRR switch and fallback

Umbriel folds the VRR change into the next frame commit, because a commit
of its own orphans presentation feedback (`output.cpp:1435`), and on a
failed test retries the same format without VRR. Ours warns and stays
fixed (`tty.rs:17792-17832`). Its policy `fullscreen_any` equals our 2,
`fullscreen` (content type or rule) our 3, so the policy set is already
level.

## Small ones

- Hold scanout and tearing off while an output animation runs (their
  `wlr_output_lock_attach_render`), so a window opening over a game does
  not tear mid-flight. Check ours does the same before a fullscreen fast
  path re-engages.
- A spring ends once its residual is under half a logical pixel
  (`src/core/animation.cpp:351`). Compare with `wm/core/src/motion.rs`'s
  settle test; terminal micro-frames are whole-output redraws.
- Effect-only frames capped by `effects.max_fps` through a per-output
  timer. Our motion blur and smear passes have no such cap.
- A surface on several outputs is paced by the highest-refresh one that is
  awake (`types/scene/surface.c:33`).
- Scratch buffers are dropped after 8 idle frames under a 32 MiB cap per
  output; capture buffers are rounded to 128 px blocks for reuse.
- A rejected async flip forces exactly one regular commit before the next
  async try (`TearingCommitRecovery`). Ours retries as a synced flip;
  confirm it cannot loop.
- Hot corners live on the bar's layer, not Overlay, so they never sit
  above a game. Ours are unmapped under fullscreen, which is stricter.

## Where we are already ahead

- Frame scheduling: Umbriel has no render-time prediction and commits on
  the wlroots frame event. Ours defers to a learned deadline before the
  predicted vblank and has a per-output `LowLatency` pacing mode.
- Protocols: fifo, commit-timing and content-type driving pacing, VRR and
  tearing are ours; Umbriel has none of the first two and uses
  content-type only as a rule key.
- Overlay planes: ours allow them, Umbriel uses primary and cursor only.
- Games: quiet toasts, the caffeinate hold, chrome and collectors
  unmounted under a covered output. Noctalia's only fullscreen behaviour is
  an opt-in wallpaper pause.

## Not worth taking

- Audio spectrum fed into compositor shader uniforms.
- Custom GLSL animation presets per event.
- Tearing with a visible cursor (Umbriel does not gate on it; ours drops
  to a software cursor while tearing, which is the safer read).

## Their open issues to avoid repeating

A static border effect keeps the GPU out of idle (#1044), the overview
loses blur on its first frame (#1032), an empty client blur region
overrides the rules (#998, relevant to item 3: treat an empty region as
"none sent"), and renderer-loss recovery is tested headless only.
