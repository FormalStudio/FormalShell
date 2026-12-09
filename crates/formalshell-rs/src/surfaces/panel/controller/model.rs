//! The two controller meshes `tools/bake-pad-models.py` bakes out of
//! padscope's glTF models, decoded once each on first use, with the face
//! buttons' symbols drawn onto their caps as geometry of their own.

use std::sync::OnceLock;

use fs_pad::Kind;
use fs_pad::math;

pub type Vec3 = [f32; 3];

const MAGIC: &[u8; 8] = b"FSPAD\x00\x00\x02";

/// What a vertex is made of, which the view gives a colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Shell,
    Trim,
    Control,
    /// The lightbar.
    Glow,
    /// A face button's symbol, in that button's own colour.
    Mark(Mark),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Green,
    Red,
    Blue,
    Yellow,
    Pink,
}

#[derive(Clone, Copy, Debug)]
pub struct Vertex {
    pub p: Vec3,
    pub n: Vec3,
    pub role: Role,
    /// The share of the sky the point sees past the rest of the pad, 0..1.
    pub ao: f32,
}

/// One physical control (or the body): its mesh relative to `pivot`, so
/// animating it is a turn or a shift in its own frame.
#[derive(Debug)]
pub struct Part {
    pub name: String,
    pub pivot: Vec3,
    pub min: Vec3,
    pub max: Vec3,
    pub vertices: Vec<Vertex>,
    pub triangles: Vec<[u16; 3]>,
}

#[derive(Debug)]
pub struct Model {
    pub radius: f32,
    /// The box round every part at rest.
    pub min: Vec3,
    pub max: Vec3,
    pub parts: Vec<Part>,
}

#[cfg(test)]
impl Model {
    pub fn part(&self, name: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.name == name)
    }
}

/// Which mesh a pad draws: the DualSense's for either DualSense, the Xbox
/// pad's for everything else.
pub fn for_kind(kind: Kind) -> &'static Model {
    static DUALSENSE: OnceLock<Model> = OnceLock::new();
    static XBOX: OnceLock<Model> = OnceLock::new();
    if kind.is_dualsense() {
        DUALSENSE.get_or_init(|| decode(include_bytes!("../../../../assets/controller/dualsense/dualsense.pad")).expect("the baked DualSense model decodes"))
    } else {
        XBOX.get_or_init(|| decode(include_bytes!("../../../../assets/controller/xbox/xbox.pad")).expect("the baked Xbox model decodes"))
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let out = self.data.get(self.at..self.at + N)?.try_into().ok()?;
        self.at += N;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes)
    }

    fn vec3(&mut self) -> Option<Vec3> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }
}

/// Little-endian throughout: the magic, a part count and the bounding
/// radius, then per part its name, pivot, local box, vertices (the position
/// quantized to that box as an i16 triple, the normal as an i8 triple, the
/// role and the occlusion as a byte each) and triangles as three vertex
/// indices.
fn decode(data: &[u8]) -> Option<Model> {
    let mut r = Reader { data, at: 0 };
    if r.take::<8>()? != *MAGIC {
        return None;
    }
    let count = r.u16()?;
    let radius = r.f32()?;
    let mut parts = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let len = r.u8()? as usize;
        let name = String::from_utf8(data.get(r.at..r.at + len)?.to_vec()).ok()?;
        r.at += len;
        let (pivot, min, max) = (r.vec3()?, r.vec3()?, r.vec3()?);
        let vertices = (0..r.u32()?)
            .map(|_| {
                let q: [u8; 6] = r.take()?;
                let q = [0, 1, 2].map(|i| i16::from_le_bytes([q[i * 2], q[i * 2 + 1]]));
                let p = [0, 1, 2].map(|i| min[i] + (q[i] as f32 + 32767.0) / 65534.0 * (max[i] - min[i]));
                let n: [u8; 3] = r.take()?;
                let n = math::normalize(n.map(|c| c as i8 as f32));
                let role = match r.u8()? {
                    0 => Role::Shell,
                    1 => Role::Trim,
                    2 => Role::Control,
                    3 => Role::Glow,
                    _ => return None,
                };
                Some(Vertex { p, n, role, ao: r.u8()? as f32 / 255.0 })
            })
            .collect::<Option<Vec<_>>>()?;
        let triangles = (0..r.u32()?)
            .map(|_| {
                let t = [r.u16()?, r.u16()?, r.u16()?];
                t.iter().all(|i| (*i as usize) < vertices.len()).then_some(t)
            })
            .collect::<Option<Vec<_>>>()?;
        let mut part = Part { name, pivot, min, max, vertices, triangles };
        let mut triangles = std::mem::take(&mut part.triangles);
        triangles.sort_by_key(|t| near_order(&part, *t));
        part.triangles = triangles;
        if let Some((mark, strokes)) = symbol(&part.name) {
            draw_symbol(&mut part, mark, strokes);
        }
        parts.push(part);
    }
    let min = parts.iter().fold([f32::MAX; 3], |m, p| [0, 1, 2].map(|i| m[i].min(p.pivot[i] + p.min[i])));
    let max = parts.iter().fold([f32::MIN; 3], |m, p| [0, 1, 2].map(|i| m[i].max(p.pivot[i] + p.max[i])));
    (r.at == data.len()).then_some(Model { radius, min, max, parts })
}

/// A key that puts triangles near each other in the part next to each other
/// in its list, so drawing them walks the frame's rows a patch at a time:
/// the triangle's first corner on a 32-cell grid, its three axes' bits
/// interleaved.
fn near_order(part: &Part, t: [u16; 3]) -> u32 {
    let p = part.vertices[t[0] as usize].p;
    let cell = [0, 1, 2].map(|i| ((p[i] - part.min[i]) / (part.max[i] - part.min[i]).max(1e-6) * 31.0) as u32);
    (0..5).fold(0, |key, bit| key | (0..3).fold(0, |k, axis| k | (cell[axis] >> bit & 1) << (bit * 3 + axis)))
}

/// A symbol as strokes in a square from -1 to 1, x right and y toward the
/// player; a run whose last point is its first closes.
type Strokes = &'static [&'static [[f32; 2]]];

const CROSS: Strokes = &[&[[-0.8, -0.8], [0.8, 0.8]], &[[-0.8, 0.8], [0.8, -0.8]]];
const SQUARE: Strokes = &[&[[-0.78, -0.78], [0.78, -0.78], [0.78, 0.78], [-0.78, 0.78], [-0.78, -0.78]]];
const TRIANGLE: Strokes = &[&[[0.0, -0.9], [0.92, 0.7], [-0.92, 0.7], [0.0, -0.9]]];
const CIRCLE: Strokes = &[&[
    [0.9, 0.0],
    [0.78, 0.45],
    [0.45, 0.78],
    [0.0, 0.9],
    [-0.45, 0.78],
    [-0.78, 0.45],
    [-0.9, 0.0],
    [-0.78, -0.45],
    [-0.45, -0.78],
    [0.0, -0.9],
    [0.45, -0.78],
    [0.78, -0.45],
    [0.9, 0.0],
]];
const LETTER_A: Strokes = &[&[[-0.7, 0.9], [0.0, -0.9], [0.7, 0.9]], &[[-0.38, 0.3], [0.38, 0.3]]];
const LETTER_B: Strokes = &[
    &[[-0.5, 0.0], [0.15, 0.0], [0.5, -0.2], [0.5, -0.7], [0.15, -0.9], [-0.5, -0.9], [-0.5, 0.9], [0.2, 0.9], [0.6, 0.68], [0.6, 0.22], [0.2, 0.0]],
];
const LETTER_X: Strokes = &[&[[-0.65, -0.9], [0.65, 0.9]], &[[-0.65, 0.9], [0.65, -0.9]]];
const LETTER_Y: Strokes = &[&[[-0.7, -0.9], [0.0, 0.05], [0.7, -0.9]], &[[0.0, 0.05], [0.0, 0.9]]];

fn symbol(part: &str) -> Option<(Mark, Strokes)> {
    Some(match part {
        "btn_cross" => (Mark::Blue, CROSS),
        "btn_circle" => (Mark::Red, CIRCLE),
        "btn_square" => (Mark::Pink, SQUARE),
        "btn_triangle" => (Mark::Green, TRIANGLE),
        "btn_a" => (Mark::Green, LETTER_A),
        "btn_b" => (Mark::Red, LETTER_B),
        "btn_x" => (Mark::Blue, LETTER_X),
        "btn_y" => (Mark::Yellow, LETTER_Y),
        _ => return None,
    })
}

/// The symbol's half size as a share of the cap's, its stroke's half width
/// as a share of its own size, and how far over the cap's crown it floats.
const SYMBOL_SIZE: f32 = 0.52;
const SYMBOL_STROKE: f32 = 0.15;
const SYMBOL_LIFT: f32 = 0.5;

/// Lays `strokes` flat over the button's cap: the plane through the top of
/// the vertices that face the way the cap does, which on the Xbox pad is not
/// straight up.
fn draw_symbol(part: &mut Part, mark: Mark, strokes: Strokes) {
    let cap: Vec<&Vertex> = part.vertices.iter().filter(|v| v.n[1] > 0.8).collect();
    if cap.is_empty() {
        return;
    }
    let up = math::normalize(cap.iter().fold([0.0; 3], |a, v| math::add(a, v.n)));
    let centre = math::scale(cap.iter().fold([0.0; 3], |a, v| math::add(a, v.p)), 1.0 / cap.len() as f32);
    let crown = cap.iter().map(|v| math::dot(math::sub(v.p, centre), up)).fold(0.0, f32::max);
    let right = math::normalize(math::sub([1.0, 0.0, 0.0], math::scale(up, up[0])));
    let toward = math::cross(right, up);
    let reach = cap.iter().map(|v| math::dot(math::sub(v.p, centre), right).abs()).fold(0.0, f32::max);
    let size = reach * SYMBOL_SIZE;
    let half = size * SYMBOL_STROKE;
    let origin = math::add(centre, math::scale(up, crown + SYMBOL_LIFT));
    let place = |x: f32, y: f32| math::add(origin, math::add(math::scale(right, x), math::scale(toward, y)));
    for run in strokes {
        for pair in run.windows(2) {
            let (a, b) = (math::scale([pair[0][0], pair[0][1], 0.0], size), math::scale([pair[1][0], pair[1][1], 0.0], size));
            let along = math::normalize(math::sub(b, a));
            // Each end runs on by the half width, which closes the corners.
            let (a, b) = (math::sub(a, math::scale(along, half)), math::add(b, math::scale(along, half)));
            let side = [-along[1] * half, along[0] * half];
            let corners = [[a[0] + side[0], a[1] + side[1]], [a[0] - side[0], a[1] - side[1]], [b[0] - side[0], b[1] - side[1]], [b[0] + side[0], b[1] + side[1]]];
            let Ok(base) = u16::try_from(part.vertices.len()) else { return };
            if base > u16::MAX - 4 {
                return;
            }
            part.vertices.extend(corners.map(|c| Vertex { p: place(c[0], c[1]), n: up, role: Role::Mark(mark), ao: 1.0 }));
            part.triangles.extend([[base, base + 2, base + 1], [base, base + 3, base + 2]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_models_decode_with_every_part_the_view_moves() {
        let ds = for_kind(Kind::DualSense);
        for name in ["body", "stick_l", "stick_r", "dpad", "l2", "r2", "touchpad", "btn_mute"] {
            assert!(ds.part(name).is_some(), "DualSense {name}");
        }
        let xbox = for_kind(Kind::Xbox);
        for name in ["body", "trigger_l", "trigger_r", "bumper_l", "btn_guide"] {
            assert!(xbox.part(name).is_some(), "Xbox {name}");
        }
        for model in [ds, xbox] {
            let triangles: usize = model.parts.iter().map(|p| p.triangles.len()).sum();
            assert!((6_000..14_000).contains(&triangles), "{triangles} triangles");
            assert!(model.parts.len() <= 32, "the view keeps a bit a part");
            assert!(model.radius > 400.0);
            for part in &model.parts {
                assert!(part.vertices.iter().all(|v| (math::length(v.n) - 1.0).abs() < 1e-3), "{}: a normal is not unit", part.name);
            }
        }
    }

    #[test]
    fn every_face_button_carries_its_symbol_over_its_cap() {
        for (kind, names) in [(Kind::DualSense, ["btn_cross", "btn_circle", "btn_square", "btn_triangle"]), (Kind::Xbox, ["btn_a", "btn_b", "btn_x", "btn_y"])] {
            for name in names {
                let part = for_kind(kind).part(name).unwrap();
                let marks: Vec<&Vertex> = part.vertices.iter().filter(|v| matches!(v.role, Role::Mark(_))).collect();
                assert!(marks.len() >= 8, "{name}: {} mark vertices", marks.len());
                let top = part.vertices.iter().filter(|v| !matches!(v.role, Role::Mark(_))).map(|v| v.p[1]).fold(f32::MIN, f32::max);
                assert!(marks.iter().all(|v| v.p[1] > top - 12.0 && v.n[1] > 0.8), "{name}: the symbol is not on the cap");
            }
        }
        let body = for_kind(Kind::DualSense).part("body").unwrap();
        assert!(body.vertices.iter().all(|v| !matches!(v.role, Role::Mark(_))));
    }

    #[test]
    fn the_dualsense_lightbar_flanks_the_touchpad() {
        let pad = for_kind(Kind::DualSense).part("touchpad").unwrap();
        let glow: Vec<&Vertex> = pad.vertices.iter().filter(|v| v.role == Role::Glow).collect();
        assert!(glow.len() > 20, "{} lightbar vertices", glow.len());
        assert!(glow.iter().any(|v| v.p[0] < 0.0) && glow.iter().any(|v| v.p[0] > 0.0));
        assert!(for_kind(Kind::Xbox).parts.iter().all(|p| p.vertices.iter().all(|v| v.role != Role::Glow)));
    }
}
