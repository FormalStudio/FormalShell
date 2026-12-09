//! A depth-buffered triangle rasterizer for the controller's mesh: four
//! samples to a pixel on a regular grid, each triangle shaded by one value
//! interpolated across it and looked up in its material's ramp, then the
//! samples averaged into premultiplied pixels.

/// Samples along each axis of a pixel.
pub const SUPER: usize = 2;
/// Entries in a material's ramp, dark to lit.
pub const RAMP: usize = 256;

/// Fractional bits of a vertex's place on the sample grid.
const SUB_BITS: i32 = 4;
const SUB: f32 = (1 << SUB_BITS) as f32;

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

/// The sample buffers, kept between frames; only the box the last frame
/// drew in is cleared.
#[derive(Default)]
pub struct Target {
    width: usize,
    height: usize,
    color: Vec<u32>,
    depth: Vec<f32>,
    /// The samples drawn since the last clear: x0, y0, x1, y1, exclusive.
    drawn: [usize; 4],
}

impl Target {
    /// Ready for a frame `width` by `height` pixels.
    pub fn begin(&mut self, width: usize, height: usize) {
        let (w, h) = (width * SUPER, height * SUPER);
        if (w, h) != (self.width, self.height) {
            (self.width, self.height) = (w, h);
            self.color = vec![0; w * h];
            self.depth = vec![0.0; w * h];
        } else {
            let [x0, y0, x1, y1] = self.drawn;
            for y in y0..y1 {
                self.color[y * w + x0..y * w + x1].fill(0);
                self.depth[y * w + x0..y * w + x1].fill(0.0);
            }
        }
        self.drawn = [w, h, 0, 0];
    }

    /// Fills the triangle where it faces the eye (clockwise on screen, y
    /// down) and is nearer than what the samples hold.
    pub fn triangle(&mut self, a: Vert, b: Vert, c: Vert, ramp: &[u32; RAMP]) {
        let fx = |v: f32| (v * SUB).round() as i32;
        let (x0, y0, x1, y1, x2, y2) = (fx(a.x), fx(a.y), fx(b.x), fx(b.y), fx(c.x), fx(c.y));
        let area = (x1 - x0) as i64 * (y2 - y0) as i64 - (x2 - x0) as i64 * (y1 - y0) as i64;
        if area <= 0 {
            return;
        }
        let half = 1 << (SUB_BITS - 1);
        let to_sample = |v: i32| (v - half + (1 << SUB_BITS) - 1) >> SUB_BITS;
        let min_x = to_sample(x0.min(x1).min(x2)).max(0);
        let min_y = to_sample(y0.min(y1).min(y2)).max(0);
        let max_x = ((x0.max(x1).max(x2) - half) >> SUB_BITS).min(self.width as i32 - 1);
        let max_y = ((y0.max(y1).max(y2) - half) >> SUB_BITS).min(self.height as i32 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        // An edge function per side, positive inside, as its value at the
        // first sample and its step per sample along x and y. A sample
        // exactly on a side belongs to the triangle whose top or left side
        // it is, so two triangles sharing the side draw it once.
        let (px, py) = ((min_x << SUB_BITS) + half, (min_y << SUB_BITS) + half);
        let side = |ax: i32, ay: i32, bx: i32, by: i32| {
            let (dx, dy) = ((bx - ax) as i64, (by - ay) as i64);
            let top_left = dy < 0 || (dy == 0 && dx > 0);
            let at = dx * (py - ay) as i64 - dy * (px - ax) as i64;
            (at - i64::from(!top_left), -dy << SUB_BITS, dx << SUB_BITS)
        };
        let (mut r0, a0, b0) = side(x0, y0, x1, y1);
        let (mut r1, a1, b1) = side(x1, y1, x2, y2);
        let (mut r2, a2, b2) = side(x2, y2, x0, y0);

        let inv = 1.0 / area as f32;
        let plane = |va: f32, vb: f32, vc: f32| {
            let (db, dc) = (vb - va, vc - va);
            let dx = (db * (y2 - y0) as f32 - dc * (y1 - y0) as f32) * inv * SUB;
            let dy = (dc * (x1 - x0) as f32 - db * (x2 - x0) as f32) * inv * SUB;
            let at = va + ((px - x0) as f32 * dx + (py - y0) as f32 * dy) / SUB;
            (at, dx, dy)
        };
        let (mut z_row, z_dx, z_dy) = plane(a.z, b.z, c.z);
        let (mut s_row, s_dx, s_dy) = plane(a.shade, b.shade, c.shade);

        let top = (RAMP - 1) as f32;
        let (x0, x1) = (min_x as usize, max_x as usize);
        for y in min_y..=max_y {
            let row = y as usize * self.width;
            let depth = &mut self.depth[row + x0..=row + x1];
            let color = &mut self.color[row + x0..=row + x1];
            let (mut w0, mut w1, mut w2) = (r0, r1, r2);
            let mut entered = false;
            for (i, (depth, color)) in depth.iter_mut().zip(color).enumerate() {
                if (w0 | w1 | w2) >= 0 {
                    entered = true;
                    let z = z_row + i as f32 * z_dx;
                    if z > *depth {
                        *depth = z;
                        *color = ramp[(s_row + i as f32 * s_dx).clamp(0.0, top) as usize];
                    }
                } else if entered {
                    // A triangle is convex: once out of it, the row is done.
                    break;
                }
                w0 += a0;
                w1 += a1;
                w2 += a2;
            }
            r0 += b0;
            r1 += b1;
            r2 += b2;
            z_row += z_dy;
            s_row += s_dy;
        }
        let d = &mut self.drawn;
        *d = [d[0].min(min_x as usize), d[1].min(min_y as usize), d[2].max(max_x as usize + 1), d[3].max(max_y as usize + 1)];
    }

    /// The frame as premultiplied RGBA, `width * height * 4` bytes, each
    /// pixel the mean of its samples.
    pub fn resolve(&self) -> Vec<u8> {
        let (w, h) = (self.width / SUPER, self.height / SUPER);
        let mut out = vec![0u8; w * h * 4];
        let [x0, y0, x1, y1] = self.drawn;
        if x0 >= x1 || y0 >= y1 {
            return out;
        }
        let n = (SUPER * SUPER) as u32;
        for y in y0 / SUPER..y1.div_ceil(SUPER) {
            for x in x0 / SUPER..x1.div_ceil(SUPER) {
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
                if sum[3] != 0 {
                    let at = (y * w + x) * 4;
                    for (o, s) in out[at..at + 4].iter_mut().zip(sum) {
                        *o = ((s + n / 2) / n) as u8;
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(c: u32) -> [u32; RAMP] {
        [c; RAMP]
    }

    fn v(x: f32, y: f32, z: f32) -> Vert {
        Vert { x, y, z, shade: 0.0 }
    }

    fn pixel(out: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        out[(y * w + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn a_clockwise_triangle_fills_and_its_mirror_is_culled() {
        let mut t = Target::default();
        t.begin(8, 8);
        let red = ramp(pack(1.0, 0.0, 0.0));
        t.triangle(v(2.0, 2.0, 1.0), v(14.0, 2.0, 1.0), v(2.0, 14.0, 1.0), &red);
        let out = t.resolve();
        assert_eq!(pixel(&out, 8, 2, 2), [255, 0, 0, 255]);
        assert_eq!(pixel(&out, 8, 7, 7), [0, 0, 0, 0]);
        t.begin(8, 8);
        t.triangle(v(2.0, 2.0, 1.0), v(2.0, 14.0, 1.0), v(14.0, 2.0, 1.0), &red);
        assert!(t.resolve().iter().all(|b| *b == 0), "a triangle facing away drew");
    }

    #[test]
    fn the_nearer_triangle_wins_whatever_the_order() {
        let (red, blue) = (ramp(pack(1.0, 0.0, 0.0)), ramp(pack(0.0, 0.0, 1.0)));
        for near_first in [true, false] {
            let mut t = Target::default();
            t.begin(8, 8);
            let far = |t: &mut Target| t.triangle(v(0.0, 0.0, 0.5), v(16.0, 0.0, 0.5), v(0.0, 16.0, 0.5), &red);
            let near = |t: &mut Target| t.triangle(v(0.0, 0.0, 0.9), v(16.0, 0.0, 0.9), v(0.0, 16.0, 0.9), &blue);
            if near_first {
                near(&mut t);
                far(&mut t);
            } else {
                far(&mut t);
                near(&mut t);
            }
            assert_eq!(pixel(&t.resolve(), 8, 1, 1), [0, 0, 255, 255]);
        }
    }

    #[test]
    fn two_triangles_sharing_an_edge_cover_every_sample_once() {
        let mut t = Target::default();
        t.begin(8, 8);
        let white = ramp(pack(1.0, 1.0, 1.0));
        t.triangle(v(1.3, 1.7, 1.0), v(13.1, 2.9, 1.0), v(3.2, 12.4, 1.0), &white);
        t.triangle(v(13.1, 2.9, 1.0), v(14.6, 13.3, 1.0), v(3.2, 12.4, 1.0), &white);
        let out = t.resolve();
        // A hole along the diagonal would leave a pixel inside part covered.
        assert_eq!(pixel(&out, 8, 3, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(&out, 8, 4, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(&out, 8, 3, 4), [255, 255, 255, 255]);
    }

    #[test]
    fn an_edge_pixel_is_part_covered_and_premultiplied() {
        let mut t = Target::default();
        t.begin(4, 4);
        t.triangle(v(0.0, 0.0, 1.0), v(3.0, 0.0, 1.0), v(0.0, 8.0, 1.0), &ramp(pack(1.0, 1.0, 1.0)));
        let p = pixel(&t.resolve(), 4, 1, 0);
        assert!(p[3] > 0 && p[3] < 255, "{p:?}");
        assert_eq!(p[0], p[3]);
    }

    #[test]
    fn a_second_frame_starts_clear() {
        let mut t = Target::default();
        t.begin(8, 8);
        t.triangle(v(0.0, 0.0, 1.0), v(16.0, 0.0, 1.0), v(0.0, 16.0, 1.0), &ramp(pack(1.0, 1.0, 1.0)));
        t.begin(8, 8);
        assert!(t.resolve().iter().all(|b| *b == 0));
    }
}
