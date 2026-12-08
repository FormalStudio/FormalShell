//! The controller turned by its gyro with every control moving as it
//! reads, after padscope's view: the baked wireframe projected on the CPU,
//! an edge drawn only while a face beside it faces the camera, fainter the
//! further back it sits, one stroke per colour and depth band.
//!
//! padscope shades in fixed colours over its own dark window and fades by
//! darkening; a card can be light, so the light theme takes darker inks
//! and the fade lowers alpha, which reads the same over a dark card.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fs_pad::math::{self, Quat};
use fs_pad::{Control, Kind, PadState};
use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;
use fs_theme::theme::Mode;
use vello_cpu::kurbo::{Affine, BezPath, Point, Rect};

use super::model::{self, Part, Vec3};
use crate::scene::{Paint, Scene};
use crate::ui::{Cx, Hit, HitWhat, On, Widget, irect};

const FOV: f32 = 0.5;
const STICK_TILT: f32 = 0.3;
const TRIGGER_TRAVEL: f32 = 0.4;
const DPAD_TILT: f32 = 0.12;
/// The stick meshes are only the caps, hanging from a pivot on top; the
/// real gimbal sits about 12 mm (60 model units) below the cap.
const STICK_GIMBAL: f32 = -60.0;
const PRESS_DEPTH: f32 = 3.5;

const BASE: [f32; 3] = [0.70, 0.75, 0.84];
const BODY: [f32; 3] = [0.48, 0.52, 0.61];
const LIGHT_BASE: [f32; 3] = [0.20, 0.24, 0.33];
const LIGHT_BODY: [f32; 3] = [0.42, 0.46, 0.55];

/// Depth bands the fade is cut into, front to back.
const BANDS: usize = 6;
/// A boundary edge (one face) still shows this far past edge-on, as a
/// share of its distance from the eye: rims read better a little round.
const RIM: f32 = 0.3;
const TOUCH_SEGMENTS: usize = 20;
const TOUCH_RADIUS: f32 = 10.0;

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
    pub fn drag(&mut self, dx: f64, dy: f64) {
        self.yaw -= dx as f32 * 0.008;
        self.pitch = (self.pitch + dy as f32 * 0.008).clamp(-1.4, 1.5);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct View3d {
    pub kind: Kind,
    pub state: PadState,
    /// The lightbar's colour, which runs along the touchpad's edges.
    pub lightbar: Option<[u8; 3]>,
    pub camera: Camera,
    pub height: f64,
    pub on: On,
}

/// The last draw's edges kept and its projection time, for `controller
/// status`.
static DRAWN: AtomicU64 = AtomicU64::new(0);
static BUILD_US: AtomicU64 = AtomicU64::new(0);

pub fn last_draw() -> (u64, u64) {
    (DRAWN.load(Ordering::Relaxed), BUILD_US.load(Ordering::Relaxed))
}

impl Widget for View3d {
    fn measure(&self, _cx: &mut Cx, avail: f64) -> (f64, f64) {
        (avail, self.height)
    }

    fn paint(&self, cx: &mut Cx, inner: Rect, path: &str) {
        let start = Instant::now();
        let t = cx.theme;
        let light = t.colors.mode == Mode::Light;
        let ink = |c: [f32; 3]| cx.a(Rgba { r: c[0], g: c[1], b: c[2], a: 1.0 });
        let (base, body) = if light { (ink(LIGHT_BASE), ink(LIGHT_BODY)) } else { (ink(BASE), ink(BODY)) };
        let accent = cx.a(t.colors.get(ColorRole::Primary));
        let rings = cx.a(t.colors.get(ColorRole::Foreground));
        let width = t.border_width;
        let model = model::for_kind(self.kind);
        let cam = Projection::new(model.radius, self.camera, inner);
        let body_q = if self.state.has_motion { self.state.orientation } else { Quat::IDENTITY };

        let mut groups: Vec<(Rgba, usize, BezPath)> = Vec::new();
        let mut stroke = |color: Rgba, band: usize, a: Point, b: Point| {
            let i = match groups.iter().position(|(c, k, _)| *c == color && *k == band) {
                Some(i) => i,
                None => {
                    groups.push((color, band, BezPath::new()));
                    groups.len() - 1
                }
            };
            groups[i].2.move_to(a);
            groups[i].2.line_to(b);
        };
        let mut drawn = 0u64;
        for part in &model.parts {
            let (local, active) = animate(self.kind, part, &self.state);
            let tint = match (part.name.as_str(), self.lightbar) {
                ("body", _) => body,
                ("touchpad", Some(c)) if self.kind.is_dualsense() => base.mix(Rgba { r: c[0] as f32 / 255.0, g: c[1] as f32 / 255.0, b: c[2] as f32 / 255.0, a: base.a }, 0.7),
                _ => base,
            };
            let color = tint.mix(accent, active);
            let world = |p: Vec3| body_q.rotate(math::add(part.pivot, local.apply(p)));
            let points: Vec<Vec3> = part.points.iter().map(|p| world(*p)).collect();
            let turn = |n: Vec3| body_q.rotate(local.turn.rotate(n));
            for seg in &part.segments {
                let (a, b) = (points[seg.a as usize], points[seg.b as usize]);
                let mid = math::scale(math::add(a, b), 0.5);
                let to_eye = math::sub(cam.eye, mid);
                let n1 = math::dot(turn(seg.n1), to_eye);
                let facing = match seg.n2 {
                    Some(n2) => n1 > 0.0 || math::dot(turn(n2), to_eye) > 0.0,
                    None => n1 > -RIM * math::length(to_eye),
                };
                if !facing {
                    continue;
                }
                let (Some((pa, da)), Some((pb, db))) = (cam.project(a), cam.project(b)) else { continue };
                drawn += 1;
                stroke(color, cam.band((da + db) / 2.0), pa, pb);
            }
        }
        if let Some(pad) = model.part("touchpad") {
            for touch in self.state.touches.iter().flatten() {
                let centre = math::add(
                    pad.pivot,
                    [pad.min[0] + (pad.max[0] - pad.min[0]) * touch[0], pad.max[1] + 1.5, pad.min[2] + (pad.max[2] - pad.min[2]) * touch[1]],
                );
                let point = |k: usize| {
                    let a = k as f32 / TOUCH_SEGMENTS as f32 * std::f32::consts::TAU;
                    cam.project(body_q.rotate(math::add(centre, [a.cos() * TOUCH_RADIUS, 0.0, a.sin() * TOUCH_RADIUS])))
                };
                for k in 0..TOUCH_SEGMENTS {
                    if let (Some((a, _)), Some((b, _))) = (point(k), point(k + 1)) {
                        stroke(rings, 0, a, b);
                    }
                }
            }
        }

        let strokes = groups
            .into_iter()
            .map(|(color, band, path)| {
                let fade = 1.0 - 0.65 * (band as f32 + 0.5) / BANDS as f32;
                (path, color.with_alpha(color.a * fade), width)
            })
            .collect();
        DRAWN.store(drawn, Ordering::Relaxed);
        BUILD_US.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);

        let cover = Scene::cover(inner, Affine::IDENTITY, 1.0);
        let mut p = cx.painter(path);
        p.shape(cover, Paint::Shape { fill: None, strokes });
        let last = p.last();
        p.finish();
        cx.done(last);
        cx.hit(Hit { rect: irect(inner), path: path.into(), on: Some(self.on.clone()), tip: None, stop: None, what: HitWhat::Drag });
    }
}

/// A part's own motion: a turn, then a shift, both in its frame.
#[derive(Clone, Copy)]
struct Local {
    turn: Quat,
    shift: Vec3,
}

impl Local {
    const REST: Local = Local { turn: Quat::IDENTITY, shift: [0.0; 3] };

    fn apply(&self, p: Vec3) -> Vec3 {
        math::add(self.turn.rotate(p), self.shift)
    }
}

const X: Vec3 = [1.0, 0.0, 0.0];
const Y: Vec3 = [0.0, 1.0, 0.0];
const Z: Vec3 = [0.0, 0.0, 1.0];

/// The part's motion in its own frame, and how lit it is (0..1).
fn animate(kind: Kind, part: &Part, s: &PadState) -> (Local, f32) {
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

/// padscope's camera: the eye on a sphere round the model at `pitch` above
/// it and turned `yaw` about y, looking at the origin with y up, far
/// enough that the bounding sphere fills the height.
struct Projection {
    eye: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
    centre: Point,
    focal: f32,
    near: f32,
    fade: (f32, f32),
}

impl Projection {
    fn new(radius: f32, camera: Camera, r: Rect) -> Projection {
        let distance = radius / (FOV * 0.5).tan() * 1.08;
        let tilted = Quat::from_axis_angle(X, -camera.pitch).rotate(Z);
        let eye = math::scale(Quat::from_axis_angle(Y, camera.yaw).rotate(tilted), distance);
        let forward = math::normalize(math::scale(eye, -1.0));
        let right = math::normalize(math::cross(forward, Y));
        let up = math::cross(right, forward);
        let focal = (r.height() as f32 / 2.0) / (FOV * 0.5).tan();
        Projection { eye, right, up, forward, centre: r.center(), focal, near: distance * 0.2, fade: (distance - radius, distance + radius) }
    }

    /// Where `p` lands on screen and how far ahead of the eye it is; none
    /// nearer than the near plane.
    fn project(&self, p: Vec3) -> Option<(Point, f32)> {
        let d = math::sub(p, self.eye);
        let depth = math::dot(d, self.forward);
        if depth < self.near {
            return None;
        }
        let k = self.focal / depth;
        Some((Point::new(self.centre.x + (math::dot(d, self.right) * k) as f64, self.centre.y - (math::dot(d, self.up) * k) as f64), depth))
    }

    fn band(&self, depth: f32) -> usize {
        let t = ((depth - self.fade.0) / (self.fade.1 - self.fade.0)).clamp(0.0, 1.0);
        ((t * BANDS as f32) as usize).min(BANDS - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Projection {
        Projection::new(477.7, Camera::default(), Rect::new(0.0, 0.0, 600.0, 300.0))
    }

    #[test]
    fn the_origin_lands_in_the_middle_and_up_is_up() {
        let cam = view();
        let (centre, depth) = cam.project([0.0; 3]).unwrap();
        assert!((centre.x - 300.0).abs() < 1e-3 && (centre.y - 150.0).abs() < 1e-3);
        assert!(depth > 0.0);
        let (above, _) = cam.project([0.0, 100.0, 0.0]).unwrap();
        assert!(above.y < centre.y, "y up the screen: {above:?}");
        let (right, _) = cam.project([100.0, 0.0, 0.0]).unwrap();
        assert!(right.x > centre.x, "x to the right: {right:?}");
    }

    #[test]
    fn the_default_camera_sits_above_and_toward_the_player() {
        let cam = view();
        assert!(cam.eye[1] > 0.0 && cam.eye[2] > 0.0, "{:?}", cam.eye);
        assert!(cam.band(cam.fade.0) == 0 && cam.band(cam.fade.1) == BANDS - 1);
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
    fn the_default_view_keeps_a_few_thousand_edges() {
        let model = model::for_kind(Kind::DualSense);
        let cam = view();
        let kept: usize = model
            .parts
            .iter()
            .map(|part| {
                part.segments
                    .iter()
                    .filter(|seg| {
                        let mid = math::scale(math::add(math::add(part.points[seg.a as usize], part.points[seg.b as usize]), math::scale(part.pivot, 2.0)), 0.5);
                        let to_eye = math::sub(cam.eye, mid);
                        let n1 = math::dot(seg.n1, to_eye);
                        match seg.n2 {
                            Some(n2) => n1 > 0.0 || math::dot(n2, to_eye) > 0.0,
                            None => n1 > -RIM * math::length(to_eye),
                        }
                    })
                    .count()
            })
            .sum();
        assert!((1500..4000).contains(&kept), "{kept} edges at the default camera");
    }
}
