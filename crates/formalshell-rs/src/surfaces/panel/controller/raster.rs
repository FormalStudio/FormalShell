//! A depth-buffered triangle rasterizer for the controller's mesh: four
//! samples to a pixel on a regular grid, each triangle shaded by one value
//! interpolated across it and looked up in its material's ramp, then the
//! samples averaged into premultiplied pixels. A triangle seen from behind
//! draws in one flat colour, the inside of its skin, wherever no front face
//! does, so a gap between two skins shows the pad's inside and never the
//! card behind it.

/// Samples along each axis of a pixel.
pub const SUPER: usize = 2;
/// Entries in a material's ramp, dark to lit.
pub const RAMP: usize = 256;

/// Fractional bits of a vertex's place on the sample grid.
const SUB_BITS: i32 = 4;
const SUB: f32 = (1 << SUB_BITS) as f32;
/// Added to a coordinate before it is cut to a whole number and taken off
/// after, so one left of the frame still rounds down.
const GUARD: f32 = 65536.0;

/// A vertex on the sample grid: `z` grows toward the eye, `shade` indexes
/// the ramp.
#[derive(Clone, Copy, Debug, Default)]
pub struct Vert {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub shade: f32,
}

/// A colour as the samples hold it: opaque, so zero stays "nothing drawn".
pub fn pack(r: f32, g: f32, b: f32) -> u32 {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    c(r) | c(g) << 8 | c(b) << 16 | 0xff00_0000
}

/// A box of samples or of pixels: x0, y0, x1, y1, the far corner exclusive.
pub type Span = [usize; 4];

pub const NOTHING: Span = [usize::MAX, usize::MAX, 0, 0];

pub fn join(a: Span, b: Span) -> Span {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn empty(s: Span) -> bool {
    s[0] >= s[2] || s[1] >= s[3]
}

/// A sample's depth with nothing drawn in it. A front face's is positive
/// and an inside face's its own less one, so whatever order they come in a
/// front face takes a sample from any inside face, and the nearest of each
/// kind from the others.
const EMPTY: f32 = -1.0;
const INSIDE: f32 = -1.0;

/// The side in samples of the squares the frame is looked over in for
/// those wholly behind front faces, where no inside face can show.
const BLOCK: usize = 8;

/// A triangle seen from behind, kept until the front faces are in.
struct Inside {
    corners: [Vert; 3],
    color: u32,
    /// The samples it reaches, the far corner inclusive.
    reach: [usize; 4],
}

/// The sample buffers, kept between frames; only the box the last frame
/// drew in is cleared.
#[derive(Default)]
pub struct Target {
    width: usize,
    height: usize,
    color: Vec<u32>,
    depth: Vec<f32>,
    /// The samples drawn since `begin` or the last `take_drawn`.
    drawn: Span,
    /// Every sample that may hold something.
    filled: Span,
    insides: Vec<Inside>,
    covered: Vec<bool>,
}

/// A triangle on the sample grid in fixed point, wound clockwise.
struct Setup {
    x: [i32; 3],
    y: [i32; 3],
    area: i64,
    /// The samples whose centres its box holds, the far corner inclusive.
    reach: [i32; 4],
}

impl Target {
    /// Ready for a frame `width` by `height` pixels; the samples it had to
    /// clear, the whole frame when the size changed.
    pub fn begin(&mut self, width: usize, height: usize) -> Span {
        let (w, h) = (width * SUPER, height * SUPER);
        let held = join(self.filled, self.drawn);
        (self.drawn, self.filled) = (NOTHING, NOTHING);
        self.insides.clear();
        if (w, h) != (self.width, self.height) {
            (self.width, self.height) = (w, h);
            self.color = vec![0; w * h];
            self.depth = vec![EMPTY; w * h];
            return [0, 0, w, h];
        }
        if !empty(held) {
            let [x0, y0, x1, y1] = held;
            for y in y0..y1 {
                self.color[y * w + x0..y * w + x1].fill(0);
                self.depth[y * w + x0..y * w + x1].fill(EMPTY);
            }
        }
        held
    }

    /// The samples drawn or restored since the last call or `begin`.
    pub fn take_drawn(&mut self) -> Span {
        self.draw_insides();
        self.filled = join(self.filled, self.drawn);
        std::mem::replace(&mut self.drawn, NOTHING)
    }

    /// `span` of `from`, a target of the same size, over this one's.
    pub fn restore(&mut self, from: &Target, span: Span) {
        if empty(span) || (self.width, self.height) != (from.width, from.height) {
            return;
        }
        let [x0, y0, x1, y1] = span;
        for y in y0..y1 {
            let row = y * self.width;
            self.color[row + x0..row + x1].copy_from_slice(&from.color[row + x0..row + x1]);
            self.depth[row + x0..row + x1].copy_from_slice(&from.depth[row + x0..row + x1]);
        }
        self.drawn = join(self.drawn, span);
    }

    fn setup(&self, a: Vert, b: Vert, c: Vert) -> Option<Setup> {
        // Rounded by a cast: `round` is a call, and this runs six times a triangle.
        let fx = |v: f32| (v * SUB + (GUARD + 0.5)) as i32 - GUARD as i32;
        let (x, y) = ([fx(a.x), fx(b.x), fx(c.x)], [fx(a.y), fx(b.y), fx(c.y)]);
        let area = (x[1] - x[0]) as i64 * (y[2] - y[0]) as i64 - (x[2] - x[0]) as i64 * (y[1] - y[0]) as i64;
        let half = 1 << (SUB_BITS - 1);
        let to_sample = |v: i32| (v - half + (1 << SUB_BITS) - 1) >> SUB_BITS;
        let reach = [
            to_sample(x[0].min(x[1]).min(x[2])).max(0),
            to_sample(y[0].min(y[1]).min(y[2])).max(0),
            ((x[0].max(x[1]).max(x[2]) - half) >> SUB_BITS).min(self.width as i32 - 1),
            ((y[0].max(y[1]).max(y[2]) - half) >> SUB_BITS).min(self.height as i32 - 1),
        ];
        (area != 0 && reach[0] <= reach[2] && reach[1] <= reach[3]).then_some(Setup { x, y, area, reach })
    }

    /// Fills the triangle where it is nearer than what the samples hold:
    /// from `ramp` facing the eye (clockwise on screen, y down), in `inside`
    /// seen from behind, where it has one: a closed solid's has none.
    pub fn triangle(&mut self, a: Vert, b: Vert, c: Vert, ramp: &[u32; RAMP], inside: Option<u32>) {
        let Some(t) = self.setup(a, b, c) else { return };
        if t.area > 0 {
            let top = (RAMP - 1) as f32;
            self.fill([a, b, c], &t, 0.0, |shade| ramp[shade.clamp(0.0, top) as usize]);
        } else if let Some(color) = inside {
            self.insides.push(Inside { corners: [a, c, b], color, reach: t.reach.map(|v| v as usize) });
        }
    }

    /// The inside faces kept since the last call, but those wholly behind
    /// front faces.
    fn draw_insides(&mut self) {
        if self.insides.is_empty() {
            return;
        }
        let insides = std::mem::take(&mut self.insides);
        let reach = insides.iter().fold([usize::MAX, usize::MAX, 0, 0], |r, i| [r[0].min(i.reach[0]), r[1].min(i.reach[1]), r[2].max(i.reach[2]), r[3].max(i.reach[3])]);
        let [bx0, by0, bx1, by1] = reach.map(|v| v / BLOCK);
        let across = bx1 - bx0 + 1;
        self.covered.clear();
        self.covered.resize(across * (by1 - by0 + 1), true);
        for y in by0 * BLOCK..((by1 + 1) * BLOCK).min(self.height) {
            let row = &self.depth[y * self.width + bx0 * BLOCK..y * self.width + ((bx1 + 1) * BLOCK).min(self.width)];
            let flags = &mut self.covered[(y / BLOCK - by0) * across..][..across];
            for (flag, block) in flags.iter_mut().zip(row.chunks(BLOCK)) {
                *flag &= block.iter().fold(true, |all, d| all & (*d > 0.0));
            }
        }
        for inside in &insides {
            let [x0, y0, x1, y1] = inside.reach.map(|v| v / BLOCK);
            let hidden = (y0..=y1).all(|y| self.covered[(y - by0) * across + x0 - bx0..=(y - by0) * across + x1 - bx0].iter().all(|c| *c));
            if hidden {
                continue;
            }
            let [a, b, c] = inside.corners;
            if let Some(t) = self.setup(a, b, c) {
                let color = inside.color;
                self.fill([a, b, c], &t, INSIDE, |_| color);
            }
        }
        self.insides = insides;
        self.insides.clear();
    }

    /// Walks the triangle's rows between its left and right sides. A side's
    /// place on a row comes from its two ends alone, taken in one order
    /// whichever triangle asks, so two triangles sharing a side cut every
    /// row at the same sample and a sample on the side goes to the one on
    /// its right.
    fn fill(&mut self, [a, b, c]: [Vert; 3], t: &Setup, behind: f32, color: impl Fn(f32) -> u32) {
        let ([x0, x1, x2], [y0, y1, y2]) = (t.x, t.y);
        let [min_x, min_y, max_x, max_y] = t.reach;
        let half = 1 << (SUB_BITS - 1);
        let (px, py) = ((min_x << SUB_BITS) + half, (min_y << SUB_BITS) + half);
        let inv = 1.0 / t.area as f32;
        let plane = |va: f32, vb: f32, vc: f32| {
            let (db, dc) = (vb - va, vc - va);
            let dx = (db * (y2 - y0) as f32 - dc * (y1 - y0) as f32) * inv * SUB;
            let dy = (dc * (x1 - x0) as f32 - db * (x2 - x0) as f32) * inv * SUB;
            let at = va + ((px - x0) as f32 * dx + (py - y0) as f32 * dy) / SUB;
            (at, dx, dy)
        };
        // Each plane's value at the box's first sample and its steps from there.
        let (z_at, z_dx, z_dy) = plane(a.z, b.z, c.z);
        let z_at = z_at + behind;
        let (s_at, s_dx, s_dy) = plane(a.shade, b.shade, c.shade);

        let mut corners = [(t.y[0], t.x[0]), (t.y[1], t.x[1]), (t.y[2], t.x[2])];
        corners.sort_unstable();
        let [top, mid, low] = corners.map(|(y, x)| (f64::from(x) / f64::from(SUB), f64::from(y) / f64::from(SUB)));
        // The first sample whose centre is at or past `v`.
        let first = |v: f64| {
            let cut = (v - 0.5) as i32;
            cut + i32::from(v - 0.5 > f64::from(cut))
        };
        let lean = |p: (f64, f64), q: (f64, f64)| (q.0 - p.0) / (q.1 - p.1);
        let long = lean(top, low);
        for (from, to) in [(top, mid), (mid, low)] {
            let rows = first(from.1).max(0)..first(to.1).min(self.height as i32);
            if rows.is_empty() {
                continue;
            }
            let short = lean(from, to);
            for y in rows {
                let centre = f64::from(y) + 0.5;
                let (xa, xb) = (top.0 + (centre - top.1) * long, from.0 + (centre - from.1) * short);
                let (start, end) = (first(xa.min(xb)).max(0), first(xa.max(xb)).min(self.width as i32));
                if start >= end {
                    continue;
                }
                let row = y as usize * self.width;
                let depth = &mut self.depth[row + start as usize..row + end as usize];
                let colors = &mut self.color[row + start as usize..row + end as usize];
                let (down, along) = ((y - min_y) as f32, (start - min_x) as f32);
                let mut z = z_at + down * z_dy + along * z_dx;
                let mut shade = s_at + down * s_dy + along * s_dx;
                // Rows are a few samples long and which of them pass is
                // anyone's guess, so both are chosen without a branch.
                for (depth, sample) in depth.iter_mut().zip(colors) {
                    let nearer = z > *depth;
                    *depth = if nearer { z } else { *depth };
                    *sample = if nearer { color(shade) } else { *sample };
                    z += z_dx;
                    shade += s_dx;
                }
            }
        }
        self.drawn = join(self.drawn, [min_x as usize, min_y as usize, max_x as usize + 1, max_y as usize + 1]);
    }

    /// The pixels `span` of samples touches, written into `out`
    /// (premultiplied RGBA, the frame's `width * height * 4` bytes), each
    /// the mean of its samples; the pixels written, as a span.
    pub fn resolve(&self, span: Span, out: &mut [u8]) -> Span {
        if empty(span) {
            return NOTHING;
        }
        let w = self.width / SUPER;
        let px = [span[0] / SUPER, span[1] / SUPER, span[2].div_ceil(SUPER), span[3].div_ceil(SUPER)];
        let n = (SUPER * SUPER) as u32;
        for y in px[1]..px[3] {
            for x in px[0]..px[2] {
                let mut sum = [0u32; 4];
                for sy in 0..SUPER {
                    let row = (y * SUPER + sy) * self.width + x * SUPER;
                    for c in &self.color[row..row + SUPER] {
                        sum[0] += c & 0xff;
                        sum[1] += (c >> 8) & 0xff;
                        sum[2] += (c >> 16) & 0xff;
                        sum[3] += c >> 24;
                    }
                }
                let at = (y * w + x) * 4;
                for (o, s) in out[at..at + 4].iter_mut().zip(sum) {
                    *o = ((s + n / 2) / n) as u8;
                }
            }
        }
        px
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Option<u32> = Some(0xff11_1111);

    fn ramp(c: u32) -> [u32; RAMP] {
        [c; RAMP]
    }

    fn v(x: f32, y: f32, z: f32) -> Vert {
        Vert { x, y, z, shade: 0.0 }
    }

    fn pixel(out: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        out[(y * w + x) * 4..][..4].try_into().unwrap()
    }

    fn resolved(t: &mut Target, w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0; w * h * 4];
        let span = t.take_drawn();
        t.resolve(span, &mut out);
        out
    }

    #[test]
    fn a_clockwise_triangle_fills_from_its_ramp_and_its_mirror_in_the_inside_colour() {
        let mut t = Target::default();
        t.begin(8, 8);
        let red = ramp(pack(1.0, 0.0, 0.0));
        t.triangle(v(2.0, 2.0, 1.0), v(14.0, 2.0, 1.0), v(2.0, 14.0, 1.0), &red, INK);
        let out = resolved(&mut t, 8, 8);
        assert_eq!(pixel(&out, 8, 2, 2), [255, 0, 0, 255]);
        assert_eq!(pixel(&out, 8, 7, 7), [0, 0, 0, 0]);
        t.begin(8, 8);
        t.triangle(v(2.0, 2.0, 1.0), v(2.0, 14.0, 1.0), v(14.0, 2.0, 1.0), &red, INK);
        assert_eq!(pixel(&resolved(&mut t, 8, 8), 8, 2, 2), [0x11, 0x11, 0x11, 255]);
    }

    #[test]
    fn the_nearer_triangle_wins_whatever_the_order() {
        let (red, blue) = (ramp(pack(1.0, 0.0, 0.0)), ramp(pack(0.0, 0.0, 1.0)));
        for near_first in [true, false] {
            let mut t = Target::default();
            t.begin(8, 8);
            let far = |t: &mut Target| t.triangle(v(0.0, 0.0, 0.5), v(16.0, 0.0, 0.5), v(0.0, 16.0, 0.5), &red, INK);
            let near = |t: &mut Target| t.triangle(v(0.0, 0.0, 0.9), v(16.0, 0.0, 0.9), v(0.0, 16.0, 0.9), &blue, INK);
            if near_first {
                near(&mut t);
                far(&mut t);
            } else {
                far(&mut t);
                near(&mut t);
            }
            assert_eq!(pixel(&resolved(&mut t, 8, 8), 8, 1, 1), [0, 0, 255, 255]);
        }
    }

    #[test]
    fn a_skin_hides_its_own_inside_at_the_same_depth() {
        let white = ramp(pack(1.0, 1.0, 1.0));
        for inside_first in [true, false] {
            let mut t = Target::default();
            t.begin(8, 8);
            let (a, b, c) = (v(0.0, 0.0, 0.5), v(16.0, 0.0, 0.5), v(0.0, 16.0, 0.5));
            if inside_first {
                t.triangle(a, c, b, &white, INK);
                t.triangle(a, b, c, &white, INK);
            } else {
                t.triangle(a, b, c, &white, INK);
                t.triangle(a, c, b, &white, INK);
            }
            assert_eq!(pixel(&resolved(&mut t, 8, 8), 8, 1, 1), [255, 255, 255, 255]);
        }
    }

    #[test]
    fn two_triangles_sharing_an_edge_cover_every_sample_once() {
        let mut t = Target::default();
        t.begin(8, 8);
        let white = ramp(pack(1.0, 1.0, 1.0));
        t.triangle(v(1.3, 1.7, 1.0), v(13.1, 2.9, 1.0), v(3.2, 12.4, 1.0), &white, INK);
        t.triangle(v(13.1, 2.9, 1.0), v(14.6, 13.3, 1.0), v(3.2, 12.4, 1.0), &white, INK);
        let out = resolved(&mut t, 8, 8);
        // A hole along the diagonal would leave a pixel inside part covered.
        assert_eq!(pixel(&out, 8, 3, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(&out, 8, 4, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(&out, 8, 3, 4), [255, 255, 255, 255]);
    }

    #[test]
    fn an_edge_pixel_is_part_covered_and_premultiplied() {
        let mut t = Target::default();
        t.begin(4, 4);
        t.triangle(v(0.0, 0.0, 1.0), v(3.0, 0.0, 1.0), v(0.0, 8.0, 1.0), &ramp(pack(1.0, 1.0, 1.0)), INK);
        let p = pixel(&resolved(&mut t, 4, 4), 4, 1, 0);
        assert!(p[3] > 0 && p[3] < 255, "{p:?}");
        assert_eq!(p[0], p[3]);
    }

    #[test]
    fn a_second_frame_starts_clear() {
        let mut t = Target::default();
        t.begin(8, 8);
        t.triangle(v(0.0, 0.0, 1.0), v(16.0, 0.0, 1.0), v(0.0, 16.0, 1.0), &ramp(pack(1.0, 1.0, 1.0)), INK);
        t.begin(8, 8);
        let mut out = vec![9; 8 * 8 * 4];
        t.resolve([0, 0, 16, 16], &mut out);
        assert!(out.iter().all(|b| *b == 0));
    }

    #[test]
    fn a_front_face_takes_its_samples_from_a_nearer_inside_face_in_either_order() {
        let (red, blue) = (ramp(pack(1.0, 0.0, 0.0)), ramp(pack(0.0, 0.0, 1.0)));
        let front = |t: &mut Target| t.triangle(v(0.0, 0.0, 0.2), v(16.0, 0.0, 0.2), v(0.0, 16.0, 0.2), &red, INK);
        // Wound the other way, nearer the eye, and reaching past the front face.
        let inside = |t: &mut Target| t.triangle(v(0.0, 0.0, 0.9), v(0.0, 32.0, 0.9), v(32.0, 0.0, 0.9), &blue, INK);
        for first in [true, false] {
            let mut t = Target::default();
            t.begin(16, 16);
            if first {
                front(&mut t);
                t.take_drawn();
                inside(&mut t);
            } else {
                inside(&mut t);
                t.take_drawn();
                front(&mut t);
            }
            t.take_drawn();
            let mut out = vec![0; 16 * 16 * 4];
            t.resolve([0, 0, 32, 32], &mut out);
            assert_eq!(pixel(&out, 16, 1, 1), [255, 0, 0, 255], "front drawn first: {first}");
            assert_eq!(pixel(&out, 16, 9, 2), [0x11, 0x11, 0x11, 255], "the inside shows where no front face is");
        }
    }

    #[test]
    fn a_span_restored_from_another_target_takes_its_samples_and_depth() {
        let (red, blue) = (ramp(pack(1.0, 0.0, 0.0)), ramp(pack(0.0, 0.0, 1.0)));
        let (mut base, mut work) = (Target::default(), Target::default());
        base.begin(8, 8);
        work.begin(8, 8);
        base.triangle(v(0.0, 0.0, 0.5), v(16.0, 0.0, 0.5), v(0.0, 16.0, 0.5), &red, INK);
        work.triangle(v(0.0, 0.0, 0.9), v(16.0, 0.0, 0.9), v(0.0, 16.0, 0.9), &blue, INK);
        work.restore(&base, [0, 0, 8, 8]);
        let out = resolved(&mut work, 8, 8);
        assert_eq!(pixel(&out, 8, 1, 1), [255, 0, 0, 255], "inside the span");
        assert_eq!(pixel(&out, 8, 5, 1), [0, 0, 255, 255], "outside it");
        // The depth came along: something behind the base's triangle stays hidden.
        work.triangle(v(0.0, 0.0, 0.2), v(16.0, 0.0, 0.2), v(0.0, 16.0, 0.2), &blue, INK);
        assert_eq!(pixel(&resolved(&mut work, 8, 8), 8, 1, 1), [255, 0, 0, 255]);
    }
}
