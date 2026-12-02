/// The mosaic's cell on a picture `w` by `h` drawn at `unit` pixels a
/// point: big enough that text under it cannot be read back on a large
/// picture, never under eight points.
pub fn mosaic_block(w: f64, h: f64, unit: f64) -> f64 {
    (8.0 * unit).max(w.max(h) / 120.0).round().max(2.0)
}

/// The box (x0, y0)..(x1, y1) of a picture `width` by `height`, four bytes
/// a pixel in any channel order, averaged over square cells `block` on a
/// side counted from the box's corner: one opaque pixel a cell, as
/// (columns, rows, pixels). The box is cut to the picture first.
pub fn pixelate(pixels: &[u8], width: usize, height: usize, box_: (i64, i64, i64, i64), block: usize) -> (usize, usize, Vec<u8>) {
    let block = block.max(1);
    let (x0, y0) = (box_.0.clamp(0, width as i64) as usize, box_.1.clamp(0, height as i64) as usize);
    let (x1, y1) = (box_.2.clamp(0, width as i64) as usize, box_.3.clamp(0, height as i64) as usize);
    if x1 <= x0 || y1 <= y0 {
        return (0, 0, Vec::new());
    }
    let cols = (x1 - x0).div_ceil(block);
    let rows = (y1 - y0).div_ceil(block);
    let mut sums = vec![[0u64; 4]; cols * rows];
    let mut counts = vec![0u64; cols * rows];
    for y in y0..y1 {
        let row = (y - y0) / block;
        let line = &pixels[(y * width + x0) * 4..(y * width + x1) * 4];
        for (i, px) in line.as_chunks::<4>().0.iter().enumerate() {
            let cell = row * cols + i / block;
            let s = &mut sums[cell];
            s[0] += px[0] as u64;
            s[1] += px[1] as u64;
            s[2] += px[2] as u64;
            s[3] += px[3] as u64;
            counts[cell] += 1;
        }
    }
    let mut out = Vec::with_capacity(cols * rows * 4);
    for (s, n) in sums.iter().zip(&counts) {
        let n = (*n).max(1);
        out.extend_from_slice(&[(s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8, 255]);
    }
    (cols, rows, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_average_their_pixels_from_the_box_corner() {
        let (w, h) = (6, 4);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x % 2 == 0 { 200 } else { 0 };
                px[(y * w + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (cols, rows, out) = pixelate(&px, w, h, (1, 0, 6, 4), 2);
        assert_eq!((cols, rows), (3, 2));
        assert_eq!(&out[..4], &[100, 100, 100, 255]);
        assert_eq!(&out[8..12], &[0, 0, 0, 255], "the last column holds one pixel");
    }

    #[test]
    fn a_box_off_the_picture_is_cut_to_it() {
        let px = vec![255u8; 4 * 4 * 4];
        assert_eq!(pixelate(&px, 4, 4, (-10, -10, 2, 2), 4).0, 1);
        assert_eq!(pixelate(&px, 4, 4, (10, 10, 20, 20), 4).0, 0);
    }

    #[test]
    fn the_block_grows_with_the_picture() {
        assert_eq!(mosaic_block(800.0, 600.0, 1.0), 8.0);
        assert_eq!(mosaic_block(3840.0, 2160.0, 1.0), 32.0);
        assert_eq!(mosaic_block(800.0, 600.0, 2.0), 16.0);
    }
}
