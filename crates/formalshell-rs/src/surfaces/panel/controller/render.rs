//! The controller as a lit solid: every part moved as its control reads,
//! turned by the gyro, seen through an orbiting perspective camera and
//! shaded per vertex under one key light fixed in the room, so a face
//! turning away from it darkens and the underside reads as one.
//!
//! The light never follows the camera. Orbiting under the pad shows its
//! back in the room's shade, lifted only by the sky's bounce and a weak
//! light at the eye that keeps its form readable.

use fs_pad::math::{self, Quat};
use fs_pad::{Control, Kind, PadState};

use super::model::{Mark, Model, Part, Role, Vec3};
use super::raster::{self, RAMP, SUPER, Target, Vert};

const STICK_TILT: f32 = 0.3;
const TRIGGER_TRAVEL: f32 = 0.4;
const DPAD_TILT: f32 = 0.12;
/// The stick meshes are only the caps, hanging from a pivot on top; the
/// real gimbal sits about 12 mm (60 model units) below the cap.
const STICK_GIMBAL: f32 = -60.0;
const PRESS_DEPTH: f32 = 3.5;

/// The eye's distance in bounding radii: near enough that the pad's near
/// edge reads larger than its far one, far enough that it does not bulge.
const DISTANCE: f32 = 2.9;
/// Room left round the pad's box for the parts that swing out of it.
const MARGIN: f32 = 1.07;

/// Toward the key light: above the pad, left of the player and a little
/// in front.
const KEY: Vec3 = [-0.42, 0.84, 0.34];
const KEY_LIGHT: f32 = 0.64;
/// The sky's bounce, on a face looking straight down and straight up.
const GROUND: f32 = 0.10;
const SKY: f32 = 0.30;
/// The light at the eye.
const EYE_LIGHT: f32 = 0.20;
const GLOSS: f32 = 0.55;
/// How much of the key light an occluded point still takes.
const KEY_IN_SHADE: f32 = 0.45;

/// The ramp's index for a fully lit face; past it the highlight takes over.
const LIT: f32 = 160.0;

const TOUCH_SEGMENTS: usize = 32;
const TOUCH_RADIUS: f32 = 34.0;
const TOUCH_WIDTH: f32 = 7.0;
const TOUCH_LIFT: f32 = 2.0;
/// Past the ring, how far the face under it is looked for: the mesh's own spacing.
const TOUCH_REACH: f32 = 9.0;

/// Yaw and pitch of the orbit, radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self { yaw: 0.0, pitch: 52f32.to_radians() }
    }
}

impl Camera {
    pub const PITCH: (f32, f32) = (-1.5, 1.5);

    pub fn drag(&mut self, dx: f64, dy: f64) {
        self.yaw -= dx as f32 * 0.008;
        self.pitch = (self.pitch + dy as f32 * 0.008).clamp(Self::PITCH.0, Self::PITCH.1);
    }
}

/// A material from its shaded colour to its lit one, and the colour its
/// highlight reaches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub shade: [f32; 3],
    pub lit: [f32; 3],
    pub shine: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub shell: Tone,
    pub trim: Tone,
    pub control: Tone,
    /// A control held or moved, by how far.
    pub active: Tone,
    /// The lightbar with nothing set.
    pub glow: [f32; 3],
    /// The face buttons' symbols, by [`Mark`].
    pub marks: [[f32; 3]; 5],
    pub touch: [f32; 3],
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

impl Tone {
    fn toward(self, to: Tone, t: f32) -> Tone {
        Tone { shade: mix(self.shade, to.shade, t), lit: mix(self.lit, to.lit, t), shine: mix(self.shine, to.shine, t) }
    }

    fn ramp(self) -> [u32; RAMP] {
        std::array::from_fn(|i| {
            let i = i as f32;
            let c = if i <= LIT { mix(self.shade, self.lit, i / LIT) } else { mix(self.lit, self.shine, (i - LIT) / (RAMP as f32 - 1.0 - LIT)) };
            raster::pack(c[0], c[1], c[2])
        })
    }

    /// One colour whatever the light, a little deeper in the shade.
    fn flat(c: [f32; 3]) -> Tone {
        Tone { shade: mix(c, [0.0; 3], 0.25), lit: c, shine: c }
    }
}

/// A part's own motion: a turn, then a shift, both in its frame.
#[derive(Clone, Copy)]
pub struct Local {
    pub turn: Quat,
    pub shift: Vec3,
}

impl Local {
    const REST: Local = Local { turn: Quat::IDENTITY, shift: [0.0; 3] };

    pub fn apply(&self, p: Vec3) -> Vec3 {
        math::add(self.turn.rotate(p), self.shift)
    }
}

const X: Vec3 = [1.0, 0.0, 0.0];
const Y: Vec3 = [0.0, 1.0, 0.0];
const Z: Vec3 = [0.0, 0.0, 1.0];

/// The part's motion in its own frame, and how lit it is (0..1).
pub fn animate(kind: Kind, part: &Part, s: &PadState) -> (Local, f32) {
    let press = |c: Control| {
        let on = s.is(c);
        (Local { turn: Quat::IDENTITY, shift: [0.0, if on { -PRESS_DEPTH } else { 0.0 }, 0.0] }, on as u8 as f32)
    };
    let stick = |i: usize, click: Control| {
        let [x, y] = s.sticks[i];
        let turn = Quat::from_axis_angle(Z, -x * STICK_TILT) * Quat::from_axis_angle(X, y * STICK_TILT);
        // About the gimbal below the cap: p' = R (p - g) + g.
        let gimbal = math::scale(Y, STICK_GIMBAL);
        let (sink, clicked) = press(click);
        let shift = math::add(math::sub(gimbal, turn.rotate(gimbal)), sink.shift);
        let tilt = ((x.hypot(y) - 0.08) / 0.92).clamp(0.0, 1.0);
        (Local { turn, shift }, clicked.max(tilt))
    };
    let trigger = |i: usize| (Local { turn: Quat::from_axis_angle(X, -s.triggers[i] * TRIGGER_TRAVEL), shift: [0.0; 3] }, s.triggers[i]);
    let dpad = || {
        let x = s.is(Control::Right) as i8 - s.is(Control::Left) as i8;
        let y = s.is(Control::Down) as i8 - s.is(Control::Up) as i8;
        let turn = Quat::from_axis_angle(Z, -(x as f32) * DPAD_TILT) * Quat::from_axis_angle(X, y as f32 * DPAD_TILT);
        (Local { turn, shift: [0.0; 3] }, (x != 0 || y != 0) as u8 as f32)
    };
    let ds = kind.is_dualsense();
    match part.name.as_str() {
        "stick_l" => stick(0, Control::L3),
        "stick_r" => stick(1, Control::R3),
        "dpad" => dpad(),
        "l2" if ds => trigger(0),
        "trigger_l" if !ds => trigger(0),
        "r2" if ds => trigger(1),
        "trigger_r" if !ds => trigger(1),
        "l1" if ds => press(Control::L1),
        "bumper_l" if !ds => press(Control::L1),
        "r1" if ds => press(Control::R1),
        "bumper_r" if !ds => press(Control::R1),
        "btn_cross" | "btn_a" => press(Control::South),
        "btn_circle" | "btn_b" => press(Control::East),
        "btn_square" | "btn_x" => press(Control::West),
        "btn_triangle" | "btn_y" => press(Control::North),
        "btn_create" | "btn_view" => press(Control::Select),
        "btn_options" | "btn_menu" => press(Control::Start),
        "btn_ps" | "btn_guide" => press(Control::Home),
        "btn_mute" => press(Control::Mic),
        "touchpad" if ds => {
            let (m, on) = press(Control::Touchpad);
            (m, on.max(s.touches.iter().any(Option::is_some) as u8 as f32 * 0.5))
        }
        _ => (Local::REST, 0.0),
    }
}

/// The eye on a sphere round the pad at `pitch` above it and turned `yaw`
/// about y, looking at the origin with y up.
pub struct Projection {
    pub eye: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
    centre: (f32, f32),
    focal: f32,
    near: f32,
}

impl Projection {
    /// `size` is the picture in pixels. The pad is drawn as large as its
    /// box, turned by `body`, fits both ways at this camera, and never
    /// larger than it is lying flat, so an orbit holds its size and only a
    /// pad stood on end draws smaller.
    pub fn new(model: &Model, body: Quat, camera: Camera, size: (f32, f32)) -> Projection {
        let distance = model.radius * DISTANCE;
        let tilted = Quat::from_axis_angle(X, -camera.pitch).rotate(Z);
        let eye = math::scale(Quat::from_axis_angle(Y, camera.yaw).rotate(tilted), distance);
        let forward = math::normalize(math::scale(eye, -1.0));
        let right = math::normalize(math::cross(forward, Y));
        let up = math::cross(right, forward);
        let near = distance * 0.2;
        // The box's corners as the eye sees them, per unit of focal length.
        let (mut wide, mut tall) = (0f32, 0f32);
        for i in 0..8 {
            let corner = [0, 1, 2].map(|k| if i >> k & 1 == 0 { model.min[k] } else { model.max[k] });
            let d = math::sub(body.rotate(corner), eye);
            let depth = math::dot(d, forward).max(near);
            wide = wide.max(math::dot(d, right).abs() / depth);
            tall = tall.max(math::dot(d, up).abs() / depth);
        }
        let deep = (model.max[2] - model.min[2]).hypot(model.max[1] - model.min[1]) * 0.5;
        let flat = size.1 * distance / deep;
        let focal = (size.0 / wide).min(size.1 / tall).min(flat) / (2.0 * MARGIN);
        Projection { eye, right, up, forward, centre: (size.0 * 0.5, size.1 * 0.5), focal, near }
    }

    /// Where `p` lands in the picture and how far ahead of the eye it is;
    /// none nearer than the near plane.
    pub fn project(&self, p: Vec3) -> Option<(f32, f32, f32)> {
        let d = math::sub(p, self.eye);
        let depth = math::dot(d, self.forward);
        if depth < self.near {
            return None;
        }
        let k = self.focal / depth;
        Some((self.centre.0 + math::dot(d, self.right) * k, self.centre.1 - math::dot(d, self.up) * k, depth))
    }
}

/// One frame's inputs.
pub struct Frame<'a> {
    pub kind: Kind,
    pub state: &'a PadState,
    /// The lightbar's colour, none while it is dark or the pad has none.
    pub lightbar: Option<[u8; 3]>,
    pub camera: Camera,
    /// The picture in pixels.
    pub size: (usize, usize),
}

/// Buffers a frame fills and the next reuses.
#[derive(Default)]
pub struct Scratch {
    target: Target,
    verts: Vec<Vert>,
}

/// The frame as premultiplied RGBA (`size.0 * size.1 * 4` bytes, clear
/// where the pad is not) and the triangles it sent to the rasterizer.
pub fn render(scratch: &mut Scratch, model: &Model, frame: &Frame, palette: &Palette) -> (Vec<u8>, usize) {
    let s = frame.state;
    let body = if s.has_motion { s.orientation } else { Quat::IDENTITY };
    let ss = SUPER as f32;
    let cam = Projection::new(model, body, frame.camera, (frame.size.0 as f32 * ss, frame.size.1 as f32 * ss));
    scratch.target.begin(frame.size.0, frame.size.1);
    let key = math::normalize(KEY);
    let mut sent = 0;

    let glow = frame.lightbar.map_or(palette.glow, |c| c.map(|v| v as f32 / 255.0));
    let glow = Tone::flat(glow).ramp();
    let marks = palette.marks.map(|c| Tone::flat(c).ramp());
    let shell = palette.shell.ramp();
    let trim = palette.trim.ramp();

    for part in &model.parts {
        let (local, active) = animate(frame.kind, part, s);
        let control = palette.control.toward(palette.active, active).ramp();
        // Part space to the room, then the lights brought back into part
        // space so a vertex is lit by dot products alone.
        let turn = body * local.turn;
        let back = Quat { w: turn.w, x: -turn.x, y: -turn.y, z: -turn.z };
        let origin = body.rotate(math::add(part.pivot, local.shift));
        let key_l = back.rotate(key);
        let sky_l = back.rotate(Y);
        let eye_l = back.rotate(math::normalize(math::sub(cam.eye, origin)));
        let half_l = math::normalize(math::add(key_l, eye_l));
        // The rows of the part-to-view matrix.
        let rows = [cam.right, cam.up, cam.forward].map(|axis| back.rotate(axis));
        let at = math::sub(origin, cam.eye);
        let offset = [math::dot(at, cam.right), math::dot(at, cam.up), math::dot(at, cam.forward)];

        scratch.verts.clear();
        scratch.verts.extend(part.vertices.iter().map(|v| {
            let depth = math::dot(rows[2], v.p) + offset[2];
            if depth < cam.near {
                return Vert { z: -1.0, ..Vert::default() };
            }
            let k = cam.focal / depth;
            let bounce = GROUND + (SKY - GROUND) * (0.5 + 0.5 * math::dot(v.n, sky_l));
            let facing = math::dot(v.n, eye_l).max(0.0);
            let lit = math::dot(v.n, key_l).max(0.0) * KEY_LIGHT * (KEY_IN_SHADE + (1.0 - KEY_IN_SHADE) * v.ao);
            let diffuse = ((bounce + EYE_LIGHT * facing) * v.ao + lit).min(1.0);
            let h = math::dot(v.n, half_l).max(0.0);
            let h2 = h * h;
            let h8 = h2 * h2 * h2 * h2;
            let gloss = h8 * h8 * h8 * GLOSS * v.ao;
            Vert {
                x: cam.centre.0 + (math::dot(rows[0], v.p) + offset[0]) * k,
                y: cam.centre.1 - (math::dot(rows[1], v.p) + offset[1]) * k,
                z: 1.0 / depth,
                shade: diffuse * LIT + gloss * (RAMP as f32 - 1.0 - LIT),
            }
        }));
        for t in &part.triangles {
            let [a, b, c] = t.map(|i| scratch.verts[i as usize]);
            if a.z < 0.0 || b.z < 0.0 || c.z < 0.0 {
                continue;
            }
            let ramp = match part.vertices[t[0] as usize].role {
                Role::Shell => &shell,
                Role::Trim => &trim,
                Role::Control => &control,
                Role::Glow => &glow,
                Role::Mark(m) => &marks[mark_index(m)],
            };
            // glTF winds a face counter-clockwise seen from outside, y up.
            scratch.target.triangle(a, c, b, ramp);
            sent += 1;
        }
    }

    if let Some(pad) = model.part("touchpad") {
        let ring = Tone::flat(palette.touch).ramp();
        let (local, _) = animate(frame.kind, pad, s);
        for touch in s.touches.iter().flatten() {
            let (x, z) = (pad.min[0] + (pad.max[0] - pad.min[0]) * touch[0], pad.min[2] + (pad.max[2] - pad.min[2]) * touch[1]);
            // The pad's face bows a little, so the ring lies flat at the
            // highest of it the ring covers.
            let reach = TOUCH_RADIUS + TOUCH_REACH;
            let under = pad.vertices.iter().filter(|v| (v.p[0] - x).abs() < reach && (v.p[2] - z).abs() < reach);
            let y = under.map(|v| v.p[1]).fold(pad.min[1], f32::max) + TOUCH_LIFT;
            let point = |k: usize, r: f32| {
                let a = k as f32 / TOUCH_SEGMENTS as f32 * std::f32::consts::TAU;
                let p = body.rotate(math::add(pad.pivot, local.apply([x + a.cos() * r, y, z + a.sin() * r])));
                cam.project(p).map(|(x, y, depth)| Vert { x, y, z: 1.0 / depth, shade: LIT })
            };
            let (inner, outer) = (TOUCH_RADIUS - TOUCH_WIDTH, TOUCH_RADIUS);
            let mut last = (point(0, inner), point(0, outer));
            for k in 1..=TOUCH_SEGMENTS {
                let next = (point(k, inner), point(k, outer));
                if let ((Some(a), Some(b)), (Some(d), Some(c))) = (last, next) {
                    // Flat on the face, so only one winding ever faces the eye.
                    for [p, q, r] in [[a, b, c], [a, c, b], [a, c, d], [a, d, c]] {
                        scratch.target.triangle(p, q, r, &ring);
                    }
                    sent += 2;
                }
                last = next;
            }
        }
    }
    (scratch.target.resolve(), sent)
}

fn mark_index(m: Mark) -> usize {
    match m {
        Mark::Green => 0,
        Mark::Red => 1,
        Mark::Blue => 2,
        Mark::Yellow => 3,
        Mark::Pink => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::super::model;
    use super::*;

    const GREY: Tone = Tone { shade: [0.2; 3], lit: [0.8; 3], shine: [1.0; 3] };

    fn palette() -> Palette {
        Palette {
            shell: GREY,
            trim: Tone { shade: [0.05; 3], lit: [0.3; 3], shine: [0.6; 3] },
            control: Tone { shade: [0.05; 3], lit: [0.3; 3], shine: [0.6; 3] },
            active: Tone::flat([1.0, 0.5, 0.0]),
            glow: [0.5; 3],
            marks: [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 0.0], [1.0, 0.0, 1.0]],
            touch: [1.0; 3],
        }
    }

    const SIZE: (usize, usize) = (420, 240);

    fn shot(kind: Kind, state: &PadState, camera: Camera, lightbar: Option<[u8; 3]>) -> Vec<u8> {
        let frame = Frame { kind, state, lightbar, camera, size: SIZE };
        render(&mut Scratch::default(), model::for_kind(kind), &frame, &palette()).0
    }

    fn deg(yaw: f32, pitch: f32) -> Camera {
        Camera { yaw: yaw.to_radians(), pitch: pitch.to_radians() }
    }

    /// Pixels fully covered and saturated: a symbol, the lightbar or a lit
    /// control, never the grey shell.
    fn coloured(px: &[u8]) -> usize {
        px.as_chunks::<4>().0.iter().filter(|p| p[3] == 255 && p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() > 120).count()
    }

    /// Mean brightness of the covered pixels, 0..255.
    fn brightness(px: &[u8]) -> f32 {
        let covered: Vec<f32> = px.as_chunks::<4>().0.iter().filter(|p| p[3] == 255).map(|p| (p[0] as f32 + p[1] as f32 + p[2] as f32) / 3.0).collect();
        covered.iter().sum::<f32>() / covered.len().max(1) as f32
    }

    fn covered(px: &[u8]) -> usize {
        px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count()
    }

    #[test]
    fn the_origin_lands_in_the_middle_and_up_is_up() {
        let m = model::for_kind(Kind::DualSense);
        let cam = Projection::new(m, Quat::IDENTITY, Camera::default(), (600.0, 300.0));
        let (x, y, depth) = cam.project([0.0; 3]).unwrap();
        assert!((x - 300.0).abs() < 1e-3 && (y - 150.0).abs() < 1e-3 && depth > 0.0);
        assert!(cam.project([0.0, 100.0, 0.0]).unwrap().1 < y, "y is up the screen");
        assert!(cam.project([100.0, 0.0, 0.0]).unwrap().0 > x, "x is to the right");
        assert!(cam.eye[1] > 0.0 && cam.eye[2] > 0.0, "the default camera sits above and toward the player: {:?}", cam.eye);
    }

    #[test]
    fn a_tilted_stick_turns_about_its_gimbal() {
        let mut s = PadState::default();
        s.sticks[0] = [1.0, 0.0];
        let model = model::for_kind(Kind::DualSense);
        let (local, lit) = animate(Kind::DualSense, model.part("stick_l").unwrap(), &s);
        assert_eq!(lit, 1.0);
        let gimbal = math::scale(Y, STICK_GIMBAL);
        let moved = local.apply(gimbal);
        assert!(math::length(math::sub(moved, gimbal)) < 1e-3, "the gimbal stays put: {moved:?}");
        let cap = local.apply([0.0; 3]);
        assert!(cap[0] > 10.0, "pushed right, the cap swings right: {cap:?}");
    }

    #[test]
    fn the_pad_fits_its_picture_at_every_camera_and_pose() {
        for kind in [Kind::DualSense, Kind::Xbox] {
            let mut poses = vec![PadState::default()];
            for axis in [X, Y, Z, [1.0, 1.0, 0.3]] {
                for turn in [0.7f32, std::f32::consts::FRAC_PI_2, 2.6] {
                    poses.push(PadState { has_motion: true, orientation: Quat::from_axis_angle(axis, turn), ..PadState::default() });
                }
            }
            for state in &poses {
                for (yaw, pitch) in [(0.0, 52.0), (180.0, 52.0), (90.0, 10.0), (0.0, 86.0), (0.0, -86.0), (140.0, -35.0)] {
                    let px = shot(kind, state, deg(yaw, pitch), None);
                    let edge = (0..SIZE.0).any(|x| px[x * 4 + 3] > 0 || px[((SIZE.1 - 1) * SIZE.0 + x) * 4 + 3] > 0)
                        || (0..SIZE.1).any(|y| px[y * SIZE.0 * 4 + 3] > 0 || px[(y * SIZE.0 + SIZE.0 - 1) * 4 + 3] > 0);
                    assert!(!edge, "{kind:?} at yaw {yaw} pitch {pitch} reaches the picture's edge");
                    assert!(covered(&px) > SIZE.0 * SIZE.1 / 16, "{kind:?} at yaw {yaw} pitch {pitch} covers {} px", covered(&px));
                }
            }
        }
    }

    #[test]
    fn the_back_shows_no_symbol_and_sits_in_the_shade() {
        for kind in [Kind::DualSense, Kind::Xbox] {
            let s = PadState::default();
            let front = shot(kind, &s, Camera::default(), None);
            let top = shot(kind, &s, deg(0.0, 86.0), None);
            assert!(coloured(&front) > 40 && coloured(&top) > 40, "{kind:?}: the face shows {} and {} symbol px", coloured(&front), coloured(&top));
            for (yaw, pitch) in [(0.0, -86.0), (0.0, -50.0), (180.0, -60.0), (140.0, -35.0), (-140.0, -35.0)] {
                let back = shot(kind, &s, deg(yaw, pitch), None);
                assert_eq!(coloured(&back), 0, "{kind:?}: a symbol shows through the back at yaw {yaw} pitch {pitch}");
                assert!(brightness(&back) < brightness(&front) * 0.72, "{kind:?}: the back at yaw {yaw} pitch {pitch} is as bright as the face ({} against {})", brightness(&back), brightness(&front));
            }
        }
    }

    #[test]
    fn the_light_stays_in_the_room_while_the_pad_turns() {
        // Turned face down by the gyro, the default camera sees the back, in the light.
        let flipped = PadState { has_motion: true, orientation: Quat::from_axis_angle(Z, std::f32::consts::PI), ..PadState::default() };
        let over = shot(Kind::DualSense, &flipped, Camera::default(), None);
        let under = shot(Kind::DualSense, &PadState::default(), deg(0.0, -52.0), None);
        assert_eq!(coloured(&over), 0);
        assert!(brightness(&over) > brightness(&under) * 1.25, "the back turned to the light reads {} against {} from below", brightness(&over), brightness(&under));
    }

    #[test]
    fn a_held_button_a_pulled_trigger_and_the_lightbar_show() {
        let rest = PadState::default();
        let mut held = PadState::default();
        held.pressed[Control::South as usize] = true;
        held.triggers[1] = 0.8;
        held.sticks[0] = [0.9, 0.0];
        for kind in [Kind::DualSense, Kind::Xbox] {
            let (a, b) = (shot(kind, &rest, Camera::default(), None), shot(kind, &held, Camera::default(), None));
            assert!(coloured(&b) > coloured(&a) + 150, "{kind:?}: held controls add {} coloured px", coloured(&b) as i64 - coloured(&a) as i64);
            let behind = (shot(kind, &rest, deg(180.0, 30.0), None), shot(kind, &held, deg(180.0, 30.0), None));
            assert!(coloured(&behind.1) > coloured(&behind.0) + 60, "{kind:?}: the pulled trigger does not show from behind");
        }
        let dark = shot(Kind::DualSense, &rest, deg(0.0, 86.0), None);
        let red = shot(Kind::DualSense, &rest, deg(0.0, 86.0), Some([255, 0, 0]));
        let reds = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[3] == 255 && p[0] > 180 && p[1] < 60 && p[2] < 60).count();
        assert!(reds(&red) > reds(&dark) + 20, "the red lightbar adds {} red px", reds(&red) as i64 - reds(&dark) as i64);
    }

    #[test]
    fn a_finger_draws_its_ring_on_the_touchpad_and_not_through_the_back() {
        let mut s = PadState::default();
        let rest = shot(Kind::DualSense, &s, deg(0.0, 86.0), None);
        s.touches[0] = Some([0.3, 0.5]);
        let whites = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[..4] == [255, 255, 255, 255]).count();
        assert!(whites(&shot(Kind::DualSense, &s, deg(0.0, 86.0), None)) > whites(&rest) + 10);
        assert_eq!(whites(&shot(Kind::DualSense, &s, deg(0.0, -86.0), None)), whites(&shot(Kind::DualSense, &PadState::default(), deg(0.0, -86.0), None)));
    }

    #[test]
    fn edges_are_antialiased() {
        let px = shot(Kind::Xbox, &PadState::default(), Camera::default(), None);
        let part = px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0 && p[3] < 255).count();
        assert!(part > 200, "{part} part-covered pixels along the silhouette");
    }
}
