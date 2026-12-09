# Controller cell and panel (2026-12-08)

Padscope (`~/Developer/padscope`, Rust and egui) folds into the shell as a
bar cell and a panel named `controller`, built like the earbuds pair. The
standalone app goes once this ships (the owner's spec and the padscope repo
are handled outside this tree).

## Shape

- `crates/fs-pad`: a new crate, since fs-devices is "no IO" and this reads
  sysfs and devfs. Discovery (padscope `discover.rs`, the uinput group,
  `has_bit`), the DualSense report parse and build with trigger effects and
  the Bluetooth CRC (with padscope's unit tests and the ignored on-device
  round trip), the Xbox four-motor hidraw report, sysfs LEDs, evdev decoding
  with padscope's button map (xpad's North/West swap, hid-generic brake and
  gas, Elite paddles, Share on KEY_RECORD, DualSense mute and Edge buttons
  off hidraw), the optional-controls filter, raw ioctls through libc
  (EVIOCGABS, EVIOCSFF, EVIOCRMFF) and the gyro complementary filter on a
  small local quaternion.
- `tools/bake-pad-models.py`: the two CC BY glTFs into
  `crates/formalshell-rs/assets/controller/{dualsense,xbox}.pad` (FSPAD v2:
  per part an indexed triangle mesh welded on a grid, i16 positions, i8
  normals rebuilt from the faces, a material role and a baked ambient
  occlusion term per vertex), the ATTRIBUTION.md files beside them. Read-only on padscope's assets.
- Service `services/devices/controller.rs`: discovery on an inotify watch of
  `/dev/input` (`Watch::dirs`), never a poll, while `Source::Controller` is
  wanted or manual lights are on; the readers (Async fds on the service
  thread) only while the panel wants `Source::ControllerInput`. The live
  frame sits in a static lock the panel's widgets read while painting, as
  the visualizer's does; the store carries presence, the LED state and a
  wake count bumped when input resumes after a quiet spell. Battery comes
  off UPower (`Power::supplies`, by native path), event driven.
- Lights: Auto writes nothing; Manual is `controllerLights` in state.json,
  applied to every pad now and on each reconnect.
- Panel: wide (1.5 x popupWidthWide), the 3D view on top (`controller/raster.rs`,
  a depth-buffered triangle rasterizer at 2x2 samples, and
  `controller/render.rs`, a perspective orbit camera and per-vertex
  lighting under a key light fixed in the room; one picture node per draw,
  kept until the pad, the camera or the theme changes), then
  Inputs, Lights, Rumble, Adaptive triggers, the model credits. A free drag
  hit (`HitWhat::Drag`) in the ui kit carries the orbit. Outputs reset on
  close.
- Cell `controller`, IPC `controller` (status, select, recenter, and set
  for the panel's lights, rumble and trigger controls),
  golden cases, USAGE.md in every spot earbuds has.

## Verification

- `just cargo test -p fs-pad`, `just lint`.
- `--panel controller` on the nested rig (no controller: the empty state).
- `--controller`, vm_only: `dev/uhid-pad.py` makes a USB DualSense
  through `/dev/uhid` in the guest, so the kernel's hid-playstation binds a
  real device (event nodes, LEDs, hidraw, battery supply), and after it an
  Xbox Wireless Controller on Bluetooth for the other model. The leg reads
  `controller status` against the stub's input, the stub's log of the
  output reports the shell sends (lightbar, player LEDs, mute LED, trigger
  effects, rumble), frames at both scales, at least 20 panel commits in 2s
  while the stick sweeps and none in 3s after close.
- Paint cost: segment counts and the view's paint time off `controller
  status` under `FS_CPU_QUOTA`.
- The on-device test against the real pad on g815, as kyandesutter with no
  surface: `cargo test -p fs-pad -- --ignored on_device`.
