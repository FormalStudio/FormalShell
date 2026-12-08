//! The two controller wireframes `tools/bake-pad-models.py` bakes out of
//! padscope's glTF models, decoded once each on first use.

use std::sync::OnceLock;

use fs_pad::Kind;

pub type Vec3 = [f32; 3];

const MAGIC: &[u8; 8] = b"FSPAD\x00\x00\x01";

/// A feature edge and the normals of the one or two faces beside it.
#[derive(Debug)]
pub struct Segment {
    pub a: u16,
    pub b: u16,
    pub n1: Vec3,
    /// None on a boundary, where one face meets nothing.
    pub n2: Option<Vec3>,
}

/// One physical control (or the body): its points relative to `pivot`, so
/// animating it is a turn or a shift in its own frame.
#[derive(Debug)]
pub struct Part {
    pub name: String,
    pub pivot: Vec3,
    pub min: Vec3,
    pub max: Vec3,
    pub points: Vec<Vec3>,
    pub segments: Vec<Segment>,
}

#[derive(Debug)]
pub struct Model {
    pub radius: f32,
    pub parts: Vec<Part>,
}

impl Model {
    pub fn part(&self, name: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.name == name)
    }
}

/// Which wireframe a pad draws: the DualSense's for either DualSense, the
/// Xbox pad's for everything else.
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

    fn normal(&mut self) -> Option<Vec3> {
        let b: [u8; 3] = self.take()?;
        Some(b.map(|c| c as i8 as f32 / 127.0))
    }
}

/// Little-endian throughout: the magic, a part count and the bounding
/// radius, then per part its name, pivot, local box, points quantized to
/// that box as i16 triples, and segments as two point indices and two
/// i8 normals (a zero second normal for a boundary).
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
        let points = (0..r.u32()?)
            .map(|_| {
                let q: [u8; 6] = r.take()?;
                let q = [0, 1, 2].map(|i| i16::from_le_bytes([q[i * 2], q[i * 2 + 1]]));
                Some([0, 1, 2].map(|i| min[i] + (q[i] as f32 + 32767.0) / 65534.0 * (max[i] - min[i])))
            })
            .collect::<Option<Vec<_>>>()?;
        let segments = (0..r.u32()?)
            .map(|_| {
                let (a, b, n1, n2) = (r.u16()?, r.u16()?, r.normal()?, r.normal()?);
                let n2 = (n2 != [0.0; 3]).then_some(n2);
                (a < points.len() as u16 && b < points.len() as u16).then_some(Segment { a, b, n1, n2 })
            })
            .collect::<Option<Vec<_>>>()?;
        parts.push(Part { name, pivot, min, max, points, segments });
    }
    (r.at == data.len()).then_some(Model { radius, parts })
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
        assert_eq!(ds.parts.iter().map(|p| p.segments.len()).sum::<usize>(), 4189);
        let xbox = for_kind(Kind::Xbox);
        for name in ["body", "trigger_l", "trigger_r", "bumper_l", "btn_guide"] {
            assert!(xbox.part(name).is_some(), "Xbox {name}");
        }
        assert_eq!(xbox.parts.iter().map(|p| p.segments.len()).sum::<usize>(), 3487);
        assert!(ds.radius > 400.0 && xbox.radius > 400.0);
    }
}
